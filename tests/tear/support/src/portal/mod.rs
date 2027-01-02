// SPDX-License-Identifier: MIT

mod bridge;
mod gating;
mod peer;
mod server;
mod surface;

pub use bridge::{BridgeClientState, BridgePeer, WallpaperReply};
pub use gating::{assert_client_cannot_see_or_bind_portal_bridge, find_portal_bridge_global};
pub use peer::PortalPeer;
pub use server::{CompositorServer, ServerConfig};
pub use surface::{SurfaceClientData, SurfacePeer, SurfaceSpec};
