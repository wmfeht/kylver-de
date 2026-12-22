// SPDX-License-Identifier: MIT

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use atspi_common::{CoordType, Role};
use serde::Serialize;
use zbus::{Connection, Proxy, proxy::CacheProperties, zvariant::OwnedObjectPath};

use super::{Bus, Code, bus};

const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";

type Object = (String, OwnedObjectPath);
type Result<T> = std::result::Result<T, Code>;

#[derive(Debug, Serialize)]
pub(super) struct Control {
    pub(super) role: String,
    pub(super) name: String,
    pub(super) parent: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) bounds_px: Option<[i32; 4]>,
}

#[derive(Default)]
pub(super) struct Tree {
    pub(super) controls: Vec<Control>,
    pub(super) truncated: bool,
}

impl Bus {
    pub(super) fn inspect(&self, limit: usize) -> Result<Tree> {
        self.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), self.read(limit))
                .await
                .map_err(|_| Code::Timeout)?
        })
    }

    async fn read(&self, limit: usize) -> Result<Tree> {
        let conn = bus::connect(self.path())
            .await
            .map_err(|_| Code::Unavailable)?;
        let window = root(&conn, self.owner.as_str()).await?;
        let tree = walk(&conn, &window, limit).await?;
        if window != root(&conn, self.owner.as_str()).await? {
            return Err(Code::StaleTarget);
        }
        Ok(tree)
    }
}

async fn accessible<'a>(conn: &Connection, owner: &'a str, path: &'a str) -> Result<Proxy<'a>> {
    zbus::proxy::Builder::<Proxy>::new(conn)
        .destination(owner)
        .map_err(|_| Code::Unavailable)?
        .path(path)
        .map_err(|_| Code::Unavailable)?
        .interface(ACCESSIBLE)
        .map_err(|_| Code::Unavailable)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|_| Code::Unavailable)
}

async fn children(node: &Proxy<'_>) -> Result<Vec<Object>> {
    node.call("GetChildren", &())
        .await
        .map_err(|_| Code::Unavailable)
}

fn only(mut children: Vec<Object>) -> Result<Object> {
    match children.len() {
        0 => Err(Code::Unavailable),
        1 => Ok(children.swap_remove(0)),
        _ => Err(Code::Ambiguous),
    }
}

async fn root(conn: &Connection, registry: &str) -> Result<Object> {
    let desktop = accessible(conn, registry, ROOT).await?;
    let (owner, path) = only(children(&desktop).await?)?;
    if !owner.starts_with(':') || owner == registry || path.as_str() != ROOT {
        return Err(Code::Unavailable);
    }
    let app = accessible(conn, &owner, ROOT).await?;
    let window = only(children(&app).await?)?;
    if window.0 != owner {
        return Err(Code::Ambiguous);
    }
    Ok(window)
}

async fn bounds(node: &Proxy<'_>) -> Option<[i32; 4]> {
    let request = node.connection().call_method(
        Some(node.destination().as_str()),
        node.path().as_str(),
        Some("org.a11y.atspi.Component"),
        "GetExtents",
        &CoordType::Window,
    );
    let reply = tokio::time::timeout(Duration::from_millis(100), request)
        .await
        .ok()?
        .ok()?;
    let (x, y, width, height) = reply.body().deserialize().ok()?;
    valid_bounds([x, y, width, height])
}

fn valid_bounds(rect: [i32; 4]) -> Option<[i32; 4]> {
    let [_, _, width, height] = rect;
    (width > 0 && height > 0 && rect.iter().all(|n| n.unsigned_abs() <= u32::from(u16::MAX)))
        .then_some(rect)
}

async fn describe(node: &Proxy<'_>, parent: Option<usize>) -> Result<Control> {
    let role_id: u32 = node
        .call("GetRole", &())
        .await
        .map_err(|_| Code::Unavailable)?;
    let role = safe_role(role_id)?;
    let name: String = node
        .get_property("Name")
        .await
        .map_err(|_| Code::Unavailable)?;
    if name.len() > 256 {
        return Err(Code::Unavailable);
    }
    Ok(Control {
        role: role.to_owned(),
        name,
        parent,
        bounds_px: bounds(node).await,
    })
}

fn safe_role(role_id: u32) -> Result<&'static str> {
    let role = Role::try_from(role_id).map_err(|_| Code::Unavailable)?;
    if role == Role::PasswordText {
        return Err(Code::ProtectedSurface);
    }
    Ok(role.name())
}

async fn walk(conn: &Connection, window: &Object, limit: usize) -> Result<Tree> {
    let mut tree = Tree::default();
    let mut queue = VecDeque::from([(window.1.clone(), None)]);
    let mut seen = HashSet::new();
    while let Some((path, parent)) = queue.pop_front() {
        if !seen.insert(path.clone()) {
            return Err(Code::Ambiguous);
        }
        let proxy = accessible(conn, &window.0, path.as_str()).await?;
        let index = tree.controls.len();
        tree.controls.push(describe(&proxy, parent).await?);
        for (owner, child) in children(&proxy).await? {
            if owner != window.0 {
                return Err(Code::Ambiguous);
            }
            if tree.controls.len() + queue.len() == limit {
                tree.truncated = true;
                break;
            }
            queue.push_back((child, Some(index)));
        }
    }
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_atspi_keeps_partial_bounds_and_omits_invalid_extents() {
        let partial = [-4, 10, 75, 19];
        assert_eq!(valid_bounds(partial), Some(partial));
        for invalid in [
            [0, 0, 0, 10],
            [0, 0, 10, -1],
            [i32::MIN, i32::MIN, 10, 10],
            [10, 10, i32::MAX, 10],
            [10, i32::MAX, 10, 10],
        ] {
            assert_eq!(valid_bounds(invalid), None);
        }
    }

    #[test]
    fn isolated_atspi_requires_one_provider_and_one_window() {
        assert_eq!(only(Vec::new()), Err(Code::Unavailable));
        let root = (
            ":1.2".to_owned(),
            OwnedObjectPath::try_from(ROOT).expect("address"),
        );
        assert_eq!(only(vec![root.clone(), root.clone()]), Err(Code::Ambiguous));
        assert_eq!(only(vec![root.clone()]), Ok(root));
    }

    #[test]
    fn isolated_atspi_rejects_password_and_unknown_roles_before_fetching_names() {
        assert_eq!(safe_role(40), Err(Code::ProtectedSurface));
        assert_eq!(safe_role(u32::MAX), Err(Code::Unavailable));
        assert_eq!(safe_role(43), Ok("button"));
    }
}
