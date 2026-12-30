// SPDX-License-Identifier: MIT

use std::{
    cell::RefCell,
    io::Cursor,
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, Stdio},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use kylver_portal::{
    dmabuf_pool::{
        BufferAllocationKind, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888,
        DmabufFormatOffer, PixelFormat,
    },
    pw_stream::{
        PwCommand, PwFramePayload, PwStreamEngine, PwStreamEvent, PwVideoFrame, StreamConfig,
    },
    wayland_capture::CursorMode,
};
use pipewire::{
    context::ContextRc,
    core::CoreRc,
    link::Link,
    main_loop::MainLoopRc,
    properties::PropertiesBox,
    spa::{
        buffer::DataType,
        param::{
            ParamType,
            format::{FormatProperties, MediaSubtype, MediaType},
            video::VideoFormat,
        },
        pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value, serialize::PodSerializer},
        sys as spa_sys,
        utils::{Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Id, Rectangle, SpaTypes},
    },
    stream::{Stream, StreamFlags, StreamListener, StreamRc, StreamState},
};

const PRIVATE_PW_CONF: &str = r#"
context.properties = { core.daemon = true core.name = pipewire-0 }
context.spa-libs = {
    support.* = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-link-factory }
    { name = libpipewire-module-access }
]
"#;

const TEST_TILED_MODIFIER: u64 = 0x0300_0000_0060_6014;
const TEST_WIDTH: u32 = 320;
const TEST_HEIGHT: u32 = 180;

struct PrivatePipeWire {
    child: Child,
}

impl PrivatePipeWire {
    fn try_start(runtime_dir: &Path) -> Option<Self> {
        let pipewire_bin = Path::new("/usr/bin/pipewire");
        if !pipewire_bin.is_file() {
            return None;
        }
        let conf_path = runtime_dir.join("pw-stream-test.conf");
        std::fs::write(&conf_path, PRIVATE_PW_CONF).expect("write private pipewire config");
        let mut child = Command::new(pipewire_bin)
            .arg("-c")
            .arg(&conf_path)
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .env("PIPEWIRE_RUNTIME_DIR", runtime_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        if wait_for_pipewire_socket(&mut child, &runtime_dir.join("pipewire-0")) {
            return Some(Self { child });
        }
        let _ = child.kill();
        let _ = child.wait();
        None
    }
}

impl Drop for PrivatePipeWire {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_for_pipewire_socket(child: &mut Child, sock: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if UnixStream::connect(sock).is_ok() {
            return true;
        }
        if child.try_wait().ok().flatten().is_some() {
            return false;
        }
        thread::sleep(Duration::from_millis(15));
    }
    false
}

fn serialize_obj(obj: &Object) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    PodSerializer::serialize(&mut cursor, &Value::Object(obj.clone())).expect("serialize pod");
    cursor.into_inner()
}

fn base_consumer_format_props() -> Vec<Property> {
    vec![
        Property::new(
            FormatProperties::MediaType.as_raw(),
            Value::Id(Id(MediaType::Video.as_raw())),
        ),
        Property::new(
            FormatProperties::MediaSubtype.as_raw(),
            Value::Id(Id(MediaSubtype::Raw.as_raw())),
        ),
        Property::new(
            FormatProperties::VideoFormat.as_raw(),
            Value::Choice(ChoiceValue::Id(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum {
                    default: Id(VideoFormat::BGRA.as_raw()),
                    alternatives: vec![
                        Id(VideoFormat::BGRA.as_raw()),
                        Id(VideoFormat::BGRx.as_raw()),
                    ],
                },
            ))),
        ),
        Property::new(
            FormatProperties::VideoSize.as_raw(),
            Value::Choice(ChoiceValue::Rectangle(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range {
                    default: Rectangle {
                        width: 640,
                        height: 480,
                    },
                    min: Rectangle {
                        width: 1,
                        height: 1,
                    },
                    max: Rectangle {
                        width: 8192,
                        height: 8192,
                    },
                },
            ))),
        ),
        Property::new(
            FormatProperties::VideoFramerate.as_raw(),
            Value::Choice(ChoiceValue::Fraction(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range {
                    default: Fraction { num: 0, denom: 1 },
                    min: Fraction { num: 0, denom: 1 },
                    max: Fraction { num: 120, denom: 1 },
                },
            ))),
        ),
    ]
}

fn build_consumer_format_pod(modifiers: Option<&[u64]>) -> Vec<u8> {
    let mut props = base_consumer_format_props();
    if let Some(mods) = modifiers {
        let alts: Vec<i64> = mods.iter().map(|&m| m as i64).collect();
        props.push(Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY
                | PropertyFlags::from_bits_retain(spa_sys::SPA_POD_PROP_FLAG_DONT_FIXATE),
            value: Value::Choice(ChoiceValue::Long(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum {
                    default: alts[0],
                    alternatives: alts,
                },
            ))),
        });
    }
    serialize_obj(&Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: props,
    })
}

fn build_consumer_buffers_pod(mask: i32) -> Vec<u8> {
    serialize_obj(&Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            Property::new(
                spa_sys::SPA_PARAM_BUFFERS_buffers,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: 4,
                        min: 2,
                        max: 16,
                    },
                ))),
            ),
            Property::new(
                spa_sys::SPA_PARAM_BUFFERS_blocks,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: 1,
                        min: 1,
                        max: 4,
                    },
                ))),
            ),
            Property::new(spa_sys::SPA_PARAM_BUFFERS_dataType, Value::Int(mask)),
        ],
    })
}

#[derive(Debug, PartialEq, Eq)]
struct ConsumerOutcome {
    reached_streaming: bool,
    received_frame: bool,
    error: Option<String>,
}

struct ConsumerShared {
    ml: MainLoopRc,
    reached_streaming: Arc<AtomicBool>,
    received_frame: Arc<AtomicBool>,
    stream_error: Rc<RefCell<Option<String>>>,
}

fn dequeue_non_empty_frame(stream: &Stream) -> bool {
    let Some(mut buf) = stream.dequeue_buffer() else {
        return false;
    };
    buf.datas_mut()
        .first()
        .is_some_and(|data| data.chunk().size() > 0)
}

fn register_consumer_listener(
    stream: &StreamRc,
    shared: &ConsumerShared,
    data_type_mask: i32,
) -> StreamListener<()> {
    let ml_state = shared.ml.clone();
    let streaming_cb = Arc::clone(&shared.reached_streaming);
    let err_cb = Rc::clone(&shared.stream_error);
    let ml_proc = shared.ml.clone();
    let frame_cb = Arc::clone(&shared.received_frame);

    stream
        .add_local_listener::<()>()
        .state_changed(move |_, _, _, new| match new {
            StreamState::Streaming => streaming_cb.store(true, Ordering::SeqCst),
            StreamState::Error(msg) => {
                *err_cb.borrow_mut() = Some(msg);
                ml_state.quit();
            }
            _ => {}
        })
        .param_changed(move |stream, _, id, pod| {
            if id == ParamType::Format.as_raw() && pod.is_some() {
                let buf_pod = build_consumer_buffers_pod(data_type_mask);
                let mut pods = vec![Pod::from_bytes(&buf_pod).expect("consumer buffer pod")];
                let _ = stream.update_params(&mut pods);
            }
        })
        .process(move |stream, _| {
            if dequeue_non_empty_frame(stream) {
                frame_cb.store(true, Ordering::SeqCst);
                ml_proc.quit();
            }
        })
        .register()
        .expect("register consumer listener")
}

fn schedule_link<'a>(
    ml: &'a MainLoopRc,
    core: &CoreRc,
    stream: &StreamRc,
    output_node_id: u32,
) -> pipewire::loop_::TimerSource<'a> {
    let link_holder: Rc<RefCell<Option<Link>>> = Rc::new(RefCell::new(None));
    let core_link = core.clone();
    let stream_link = stream.clone();
    let timer = ml.loop_().add_timer(move |_| {
        let mut lprops = PropertiesBox::new();
        lprops.insert("link.output.node", output_node_id.to_string());
        lprops.insert("link.input.node", stream_link.node_id().to_string());
        if let Ok(link) = core_link.create_object::<Link>("link-factory", &lprops) {
            *link_holder.borrow_mut() = Some(link);
        }
    });
    timer.update_timer(Some(Duration::from_millis(50)), None);
    timer
}

fn run_consumer_session(node_id: u32) -> thread::JoinHandle<ConsumerOutcome> {
    thread::spawn(move || {
        pipewire::init();
        let ml = MainLoopRc::new(None).expect("consumer mainloop");
        let ctx = ContextRc::new(&ml, None).expect("consumer context");
        let core = ctx.connect_rc(None).expect("consumer core");
        let mut props = PropertiesBox::new();
        props.insert("media.type", "Video");
        props.insert("media.category", "Capture");
        props.insert("media.role", "Screen");
        let stream = StreamRc::new(core.clone(), "pw-test-consumer", props).expect("stream");

        let shared = ConsumerShared {
            ml: ml.clone(),
            reached_streaming: Arc::new(AtomicBool::new(false)),
            received_frame: Arc::new(AtomicBool::new(false)),
            stream_error: Rc::new(RefCell::new(None)),
        };
        let mask = (1_i32 << DataType::DmaBuf.as_raw()) | (1_i32 << DataType::MemFd.as_raw());
        let _listener = register_consumer_listener(&stream, &shared, mask);

        let mods = [TEST_TILED_MODIFIER, DRM_FORMAT_MOD_LINEAR];
        let format_bytes = [
            build_consumer_format_pod(Some(&mods)),
            build_consumer_format_pod(None),
        ];
        let mut pods: Vec<&Pod> = format_bytes
            .iter()
            .map(|b| Pod::from_bytes(b).expect("format pod"))
            .collect();
        stream
            .connect(
                Direction::Input,
                Some(node_id),
                StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
                &mut pods,
            )
            .expect("consumer connect");

        let _link_timer = schedule_link(&ml, &core, &stream, node_id);
        let ml_timeout = ml.clone();
        let timeout_timer = ml.loop_().add_timer(move |_| ml_timeout.quit());
        timeout_timer.update_timer(Some(Duration::from_secs(3)), None);
        ml.run();

        let err = shared.stream_error.borrow_mut().take();
        ConsumerOutcome {
            reached_streaming: shared.reached_streaming.load(Ordering::SeqCst),
            received_frame: shared.received_frame.load(Ordering::SeqCst),
            error: err,
        }
    })
}

fn wait_for_node_id(ev_rx: &mut tokio::sync::mpsc::UnboundedReceiver<PwStreamEvent>) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(PwStreamEvent::NodeIdAssigned { node_id, .. }) = ev_rx.try_recv() {
            return node_id;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for PipeWire node_id");
}

fn sample_producer_config() -> StreamConfig {
    StreamConfig {
        stream_id: 1,
        session_label: "pw-live".to_owned(),
        stream_index: 0,
        target_label: "DP-1".to_owned(),
        width: TEST_WIDTH,
        height: TEST_HEIGHT,
        max_refresh_hz: 60,
        cursor_mode: CursorMode::Embedded,
        dmabuf_device: None,
        dmabuf_formats: vec![
            DmabufFormatOffer {
                fourcc: DRM_FORMAT_ARGB8888,
                modifiers: vec![DRM_FORMAT_MOD_LINEAR, TEST_TILED_MODIFIER],
            },
            DmabufFormatOffer {
                fourcc: DRM_FORMAT_XRGB8888,
                modifiers: vec![DRM_FORMAT_MOD_LINEAR],
            },
        ],
        shm_formats: vec![PixelFormat::Xrgb8888, PixelFormat::Argb8888],
    }
}

fn pump_producer_until_done(
    engine: &PwStreamEngine,
    ev_rx: &mut tokio::sync::mpsc::UnboundedReceiver<PwStreamEvent>,
    consumer: &thread::JoinHandle<ConsumerOutcome>,
) -> (Option<BufferAllocationKind>, usize) {
    let mut negotiated_alloc = None;
    let mut buffer_added_count = 0usize;
    let mut pushed_frames = 0u64;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !consumer.is_finished() {
        while let Ok(ev) = ev_rx.try_recv() {
            match ev {
                PwStreamEvent::FormatNegotiated { allocation, .. } => {
                    negotiated_alloc = Some(allocation);
                }
                PwStreamEvent::BufferAdded { .. } => buffer_added_count += 1,
                PwStreamEvent::SlotLeased {
                    pool_generation,
                    slot_id,
                    ..
                } => {
                    pushed_frames += 1;
                    let _ = engine.send(PwCommand::PushFrame {
                        stream_id: 1,
                        frame: PwVideoFrame {
                            width: TEST_WIDTH,
                            height: TEST_HEIGHT,
                            stride: TEST_WIDTH * 4,
                            format: PixelFormat::Argb8888,
                            payload: PwFramePayload::Slot { slot_id },
                            pool_generation,
                            slot_index: 0,
                            pts_ns: i64::try_from(pushed_frames * 16_000_000).unwrap_or(1_000_000),
                            damage: Vec::new(),
                            cursor: None,
                        },
                    });
                }
                PwStreamEvent::Error { message, .. } => {
                    panic!("unexpected producer stream error: {message}");
                }
                _ => {}
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    (negotiated_alloc, buffer_added_count)
}

#[test]
fn private_pipewire_negotiates_filtered_formats_and_delivers_frames() {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .expect("XDG_RUNTIME_DIR");
    let Some(_pw) = PrivatePipeWire::try_start(&runtime_dir) else {
        return;
    };

    let engine = PwStreamEngine::start().expect("PwStreamEngine::start");
    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel();
    engine
        .send(PwCommand::CreateStream {
            config: sample_producer_config(),
            event_tx: ev_tx,
        })
        .expect("CreateStream");
    let node_id = wait_for_node_id(&mut ev_rx);

    let consumer = run_consumer_session(node_id);
    let (negotiated_alloc, buffer_added_count) =
        pump_producer_until_done(&engine, &mut ev_rx, &consumer);

    let outcome = consumer.join().expect("consumer thread");
    assert_eq!(
        outcome,
        ConsumerOutcome {
            reached_streaming: true,
            received_frame: true,
            error: None,
        }
    );
    assert_eq!(negotiated_alloc, Some(BufferAllocationKind::MemFd));
    assert!(buffer_added_count >= 2, "expected >= 2 buffers allocated");

    let _ = engine.send(PwCommand::DestroyStream { stream_id: 1 });
    engine.shutdown();
}
