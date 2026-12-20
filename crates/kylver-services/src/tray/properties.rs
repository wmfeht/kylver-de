// SPDX-License-Identifier: MIT

//! Read registered SNI properties, including legacy pixmap variants.
use super::*;
use zbus::names::InterfaceName;

type Pixmaps = Vec<(i32, i32, Vec<u8>)>;
type Properties = HashMap<String, OwnedValue>;

fn unbox<'a, 'v>(mut value: &'a Value<'v>) -> &'a Value<'v> {
    while let Value::Value(inner) = value {
        value = inner;
    }
    value
}

fn parse_pixmap(elem: &Value<'_>) -> Option<(i32, i32, Vec<u8>)> {
    let Value::Structure(s) = unbox(elem) else {
        return None;
    };
    let [width, height, data] = s.fields() else {
        return None;
    };
    let w = i32::try_from(width).ok()?;
    let h = i32::try_from(height).ok()?;
    let Value::Array(bytes) = data else {
        return None;
    };
    Some((
        w,
        h,
        bytes.iter().filter_map(|b| u8::try_from(b).ok()).collect(),
    ))
}

fn parse_pixmaps_value(val: &OwnedValue) -> Option<Pixmaps> {
    if let Ok(list) = Pixmaps::try_from(val.clone()) {
        return Some(list);
    }
    let Value::Array(arr) = unbox(val) else {
        return None;
    };
    Some(arr.iter().filter_map(parse_pixmap).collect())
}

fn prop_pixmaps(
    props: &HashMap<String, OwnedValue>,
    key: &str,
) -> Option<Vec<(i32, i32, Vec<u8>)>> {
    let val = props.get(key)?;
    parse_pixmaps_value(val)
}

pub(super) struct Registration {
    pub(super) service_key: String,
    pub(super) bus_name: String,
    pub(super) object_path: String,
}

async fn read_properties(
    props_proxy: &PropertiesProxy<'_>,
    iface: &InterfaceName<'_>,
) -> Option<Properties> {
    if let Ok(map) = props_proxy.get_all(iface.clone()).await {
        return Some(map);
    }
    let mut map = HashMap::new();
    for prop in [
        "Id",
        "Title",
        "Status",
        "IconName",
        "AttentionIconName",
        "IconThemePath",
        "IconPixmap",
        "AttentionIconPixmap",
        "ToolTip",
        "ItemIsMenu",
        "Menu",
    ] {
        if let Ok(val) = props_proxy.get(iface.clone(), prop).await {
            map.insert(prop.to_owned(), val);
        }
    }
    (!map.is_empty()).then_some(map)
}

async fn fetch_missing(
    proxy: &PropertiesProxy<'_>,
    iface: &InterfaceName<'_>,
    name: &str,
    target: &mut Option<Pixmaps>,
) -> bool {
    if target.as_ref().is_some_and(|list| !list.is_empty()) {
        return false;
    }
    let Ok(value) = proxy.get(iface.clone(), name).await else {
        return false;
    };
    let Some(list) = parse_pixmaps_value(&value).filter(|list| !list.is_empty()) else {
        return false;
    };
    *target = Some(list);
    true
}

struct ItemIcon {
    status: TrayStatus,
    icon_name: Option<String>,
    attention_icon_name: Option<String>,
    icon_theme_path: Option<String>,
    icon_pixmaps: Option<Pixmaps>,
    attention_icon_pixmaps: Option<Pixmaps>,
}
impl ItemIcon {
    fn from_properties(all: &Properties) -> Self {
        let status = prop_string(all, "Status")
            .map(|s| TrayStatus::parse(&s))
            .unwrap_or(TrayStatus::Active);
        let icon_name = prop_string(all, "IconName").filter(|s| !s.is_empty());
        let attention_icon_name = prop_string(all, "AttentionIconName").filter(|s| !s.is_empty());
        let icon_theme_path = prop_string(all, "IconThemePath").filter(|s| !s.is_empty());

        let icon_pixmaps = prop_pixmaps(all, "IconPixmap");
        let attention_icon_pixmaps = if status == TrayStatus::NeedsAttention {
            prop_pixmaps(all, "AttentionIconPixmap")
        } else {
            None
        };
        Self {
            status,
            icon_name,
            attention_icon_name,
            icon_theme_path,
            icon_pixmaps,
            attention_icon_pixmaps,
        }
    }
    fn resolve(&self, service: &TrayServiceInner, active_themes: &[String]) -> ResolvedTrayIcon {
        resolve_sni_icon(
            &SniIconInput {
                status: self.status,
                icon_name: self.icon_name.as_deref(),
                attention_icon_name: self.attention_icon_name.as_deref(),
                icon_theme_path: self.icon_theme_path.as_deref(),
                icon_pixmaps: self.icon_pixmaps.as_deref(),
                attention_icon_pixmaps: self.attention_icon_pixmaps.as_deref(),
            },
            &service.icon_dirs,
            active_themes,
            &service.icon_cache_dir,
        )
    }
    async fn resolve_with_retry(
        &mut self,
        service: &TrayServiceInner,
        proxy: &PropertiesProxy<'_>,
        iface: &InterfaceName<'_>,
    ) -> ResolvedTrayIcon {
        let themes = detect_active_icon_themes();
        let resolved = self.resolve(service, &themes);
        if resolved.icon_path.is_some() {
            return resolved;
        }
        let attention = self.status == TrayStatus::NeedsAttention
            && fetch_missing(
                proxy,
                iface,
                "AttentionIconPixmap",
                &mut self.attention_icon_pixmaps,
            )
            .await;
        let normal = fetch_missing(proxy, iface, "IconPixmap", &mut self.icon_pixmaps).await;
        if attention || normal {
            self.resolve(service, &themes)
        } else {
            resolved
        }
    }
}

impl Registration {
    pub(super) async fn fetch(
        self,
        conn: &Connection,
        dbus_proxy: Option<&DBusProxy<'_>>,
        service: &TrayServiceInner,
    ) -> Option<TrayItem> {
        let Self {
            service_key,
            bus_name,
            object_path,
        } = self;
        let props_proxy = PropertiesProxy::builder(conn)
            .destination(bus_name.to_owned())
            .ok()?
            .path(object_path.to_owned())
            .ok()?
            .build()
            .await
            .ok()?;

        let iface = zbus::names::InterfaceName::try_from(SNI_INTERFACE).ok()?;
        let all = read_properties(&props_proxy, &iface).await?;
        let id = prop_string(&all, "Id").unwrap_or_else(|| service_key.to_owned());
        let title = prop_string(&all, "Title").unwrap_or_else(|| id.clone());
        let mut icon = ItemIcon::from_properties(&all);
        let resolved = icon.resolve_with_retry(service, &props_proxy, &iface).await;
        let ItemIcon {
            status,
            icon_name,
            icon_theme_path,
            ..
        } = icon;
        let ResolvedTrayIcon {
            icon_path,
            is_symbolic,
            pixmap,
        } = resolved;

        let (tooltip_title, tooltip_description) = tooltip(&all);
        let item_is_menu = prop_bool(&all, "ItemIsMenu").unwrap_or(false);
        let menu_path = all
            .get("Menu")
            .and_then(|v| OwnedObjectPath::try_from(v.clone()).ok())
            .map(|p| p.to_string())
            .filter(|p| !p.is_empty() && p != "/");

        let owner_pid = owner_pid(dbus_proxy, &bus_name).await;
        Some(TrayItem {
            service_key,
            bus_name,
            owner_pid,
            object_path,
            id,
            title,
            status,
            icon_name,
            icon_theme_path,
            icon_path,
            is_symbolic,
            pixmap,
            tooltip_title,
            tooltip_description,
            item_is_menu,
            menu_path,
        })
    }
}

fn tooltip(all: &Properties) -> (Option<String>, Option<String>) {
    all.get("ToolTip")
        .and_then(|v| {
            <(String, Vec<(i32, i32, Vec<u8>)>, String, String)>::try_from(v.clone()).ok()
        })
        .map_or((None, None), |(_, _, t, d)| {
            (
                (!t.trim().is_empty()).then_some(t),
                (!d.trim().is_empty()).then_some(d),
            )
        })
}

async fn owner_pid(dbus_proxy: Option<&DBusProxy<'_>>, bus_name: &str) -> Option<u32> {
    match (dbus_proxy, zbus::names::BusName::try_from(bus_name).ok()) {
        (Some(dbus), Some(parsed_bus)) => dbus
            .get_connection_unix_process_id(parsed_bus)
            .await
            .ok()
            .filter(|&pid| pid > 0),
        _ => None,
    }
}
