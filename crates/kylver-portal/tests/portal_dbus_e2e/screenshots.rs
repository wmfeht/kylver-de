// SPDX-License-Identifier: MIT

use super::*;

struct MockScreenshotProvider {
    interactive_started_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    pick_started_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    block_pick_until_cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl MockScreenshotProvider {
    fn new() -> Self {
        Self {
            interactive_started_tx: Arc::new(Mutex::new(None)),
            pick_started_tx: Arc::new(Mutex::new(None)),
            block_pick_until_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    fn arm_interactive_started(&self) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        *self
            .interactive_started_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);
        rx
    }

    fn arm_pick_started(&self) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        *self
            .pick_started_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);
        rx
    }
}

impl ScreenshotProvider for MockScreenshotProvider {
    fn capture_noninteractive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, CapturedImage> {
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }
            // 2x2 solid RGBA8 image (#3399FF).
            let rgba = vec![
                51, 153, 255, 255, 51, 153, 255, 255, 51, 153, 255, 255, 51, 153, 255, 255,
            ];
            CapturedImage::new(2, 2, rgba).map_err(|err| ScreenshotError::Capture(err.to_string()))
        })
    }

    fn capture_interactive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, PathBuf> {
        let started_tx = Arc::clone(&self.interactive_started_tx);
        Box::pin(async move {
            if let Some(tx) = started_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let _ = tx.send(());
            }
            cancel_token.cancelled().await;
            Err(ScreenshotError::Cancelled)
        })
    }

    fn pick_color_rgb8<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, (u8, u8, u8)> {
        let started_tx = Arc::clone(&self.pick_started_tx);
        let block = self.block_pick_until_cancel.load(Ordering::SeqCst);
        Box::pin(async move {
            if let Some(tx) = started_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let _ = tx.send(());
            }
            if block {
                cancel_token.cancelled().await;
                return Err(ScreenshotError::Cancelled);
            }
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }
            Ok((51, 153, 255))
        })
    }
}

pub(super) async fn run(tmp: &IsolatedTempDir, bus: &PrivateDbusDaemon) {
    let portal_conn = bus.connect().await;
    let requests = RequestRegistry::new();
    let provider = Arc::new(MockScreenshotProvider::new());
    let screenshots_dir = tmp.cache_dir.join("kylver").join("portal-screenshots");
    let screenshot_backend = ScreenshotBackend::with_provider(
        requests.clone(),
        Arc::clone(&provider) as Arc<dyn ScreenshotProvider>,
    )
    .with_screenshots_dir(screenshots_dir.clone());

    screenshot_backend
        .register(&portal_conn)
        .await
        .expect("register ScreenshotBackend");
    claim_name(&portal_conn, PORTAL_BUS_NAME).await;

    let client_conn = bus.connect().await;
    let ss_proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_SCREENSHOT_INTERFACE,
    )
    .await;

    check_saved_image(&ss_proxy, &screenshots_dir).await;
    check_color(&ss_proxy).await;
    cancel_interactive(&ss_proxy, &client_conn, &provider).await;
    cancel_color(&ss_proxy, &client_conn, &provider).await;
}

async fn check_saved_image(ss_proxy: &Proxy<'static>, screenshots_dir: &Path) {
    // 1. Non-interactive Screenshot -> atomic 0o600 PNG + file:// URI.
    let req1 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ss/shot1")
        .expect("req1");
    let mut opts = HashMap::new();
    opts.insert("interactive".to_owned(), OwnedValue::from(false));
    let (shot_code, shot_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        ss_proxy.call("Screenshot", &(req1, "org.test.App", "", &opts)),
    )
    .await
    .expect("Screenshot timeout")
    .expect("Screenshot RPC");
    assert_eq!(shot_code, PORTAL_RESPONSE_SUCCESS);
    let uri: String = shot_res
        .get("uri")
        .expect("uri key")
        .clone()
        .try_into()
        .expect("uri string");
    let file_path = Path::new(
        uri.strip_prefix("file://")
            .expect("screenshot uri must start with file://"),
    );
    assert!(
        file_path.starts_with(screenshots_dir),
        "screenshot must be written inside isolated temp dir: {}",
        file_path.display()
    );
    assert!(file_path.exists(), "screenshot PNG must exist on disk");
    let png_mode = fs::metadata(file_path)
        .expect("png metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(png_mode, 0o600, "screenshot PNG must be mode 0o600");
    let decoded = image::open(file_path).expect("decode saved PNG").to_rgba8();
    assert_eq!(decoded.dimensions(), (2, 2));
    assert_eq!(decoded.get_pixel(0, 0).0, [51, 153, 255, 255]);
}

async fn check_color(ss_proxy: &Proxy<'static>) {
    // 2. PickColor -> normalized sRGB (f64, f64, f64).
    let req2 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ss/pick1")
        .expect("req2");
    let (pick_code, pick_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        ss_proxy.call(
            "PickColor",
            &(
                req2,
                "org.test.App",
                "",
                &HashMap::<String, OwnedValue>::new(),
            ),
        ),
    )
    .await
    .expect("PickColor timeout")
    .expect("PickColor RPC");
    assert_eq!(pick_code, PORTAL_RESPONSE_SUCCESS);
    let (r, g, b): (f64, f64, f64) = pick_res
        .get("color")
        .expect("color key")
        .clone()
        .try_into()
        .expect("color (ddd)");
    assert!((r - 51.0 / 255.0).abs() < 1e-6);
    assert!((g - 153.0 / 255.0).abs() < 1e-6);
    assert!((b - 1.0).abs() < 1e-6);
}

async fn cancel_interactive(
    ss_proxy: &Proxy<'static>,
    client_conn: &Connection,
    provider: &MockScreenshotProvider,
) {
    // 3. Mid-flight Request.Close() on interactive Screenshot cancels cleanly (code 1).
    let req_cancel =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ss/cancel1")
            .expect("req_cancel");
    let started_rx = provider.arm_interactive_started();
    let ss_proxy_cancel = ss_proxy.clone();
    let req_for_call = req_cancel.clone();
    let interactive_task = tokio::spawn(async move {
        let mut iopts = HashMap::new();
        iopts.insert("interactive".to_owned(), OwnedValue::from(true));
        ss_proxy_cancel
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "Screenshot",
                &(req_for_call, "org.test.App", "", &iopts),
            )
            .await
    });

    timeout(RPC_TIMEOUT, started_rx)
        .await
        .expect("interactive screenshot did not start")
        .expect("interactive started sender dropped");

    let req_proxy = request_proxy(client_conn, req_cancel.clone())
        .await
        .expect("Request proxy");
    let (): () = timeout(RPC_TIMEOUT, req_proxy.call("Close", &()))
        .await
        .expect("Request.Close timeout")
        .expect("Request.Close RPC");

    assert_cancelled(interactive_task, "interactive_task").await;
}

async fn cancel_color(
    ss_proxy: &Proxy<'static>,
    client_conn: &Connection,
    provider: &MockScreenshotProvider,
) {
    // 4. Mid-flight Request.Close() on PickColor cancels cleanly (code 1).
    provider
        .block_pick_until_cancel
        .store(true, Ordering::SeqCst);
    let req_pick_cancel =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ss/pick_cancel")
            .expect("req_pick_cancel");
    let pick_started_rx = provider.arm_pick_started();
    let ss_proxy_pick = ss_proxy.clone();
    let req_for_pick = req_pick_cancel.clone();
    let pick_task = tokio::spawn(async move {
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        ss_proxy_pick
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "PickColor",
                &(req_for_pick, "org.test.App", "", &empty),
            )
            .await
    });

    timeout(RPC_TIMEOUT, pick_started_rx)
        .await
        .expect("PickColor did not start")
        .expect("PickColor started sender dropped");

    let pick_req_proxy = request_proxy(client_conn, req_pick_cancel)
        .await
        .expect("PickColor Request proxy");
    let (): () = timeout(RPC_TIMEOUT, pick_req_proxy.call("Close", &()))
        .await
        .expect("PickColor Request.Close timeout")
        .expect("PickColor Request.Close RPC");

    assert_cancelled(pick_task, "pick_task").await;
}

async fn assert_cancelled(
    task: tokio::task::JoinHandle<zbus::Result<(u32, HashMap<String, OwnedValue>)>>,
    name: &str,
) {
    let (code, results) = timeout(RPC_TIMEOUT, task)
        .await
        .unwrap_or_else(|e| panic!("{name} join timeout: {e:?}"))
        .unwrap_or_else(|e| panic!("{name} join: {e:?}"))
        .unwrap_or_else(|e| panic!("{name} RPC: {e:?}"));
    assert_eq!(code, PORTAL_RESPONSE_CANCELLED);
    assert!(results.is_empty());
}
