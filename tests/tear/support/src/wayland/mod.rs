// SPDX-License-Identifier: MIT

mod dispatch;
mod display;
mod pump;
mod registry;
mod shm;

pub use dispatch::{HandleEvent, TestDispatch, pong_wm_base};
pub use display::{
    build_display, connect_pair, create_headless_display, create_isolated_display,
    init_headless_compositor, insert_pair_client, insert_raw_client, new_display,
    secondary_output_summary,
};
pub use pump::{
    dispatch_server, pump_best_effort, pump_client_once, pump_queue, pump_rounds, pump_server_only,
    read_events, record_first_error,
};
pub use registry::RegistryOnlyClient;
pub use shm::{
    OwnedShmBuffer, ShmBuffer, ShmSpec, create_owned_shm_buffer, create_shm_buffer,
    create_shm_buffer_from_spec, memfd_with_bytes,
};
