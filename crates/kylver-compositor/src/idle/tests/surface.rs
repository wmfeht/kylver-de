// SPDX-License-Identifier: MIT

use super::Fixture;
use kylver_core::Action;
use rustix::fs::{MemfdFlags, memfd_create};
use std::os::fd::AsFd;
use wayland_client::protocol::{wl_buffer, wl_shm, wl_shm_pool, wl_surface};
use wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1;

pub(super) fn attach_shm(
    fixture: &Fixture,
    shm: &wl_shm::WlShm,
    surf: &wl_surface::WlSurface,
    (w, h): (u32, u32),
) -> (std::fs::File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
    let qh = &fixture.qh;
    let stride = (w * 4) as i32;
    let byte_len = (w * h * 4) as usize;
    let name = match fixture.client.profile {
        super::Profile::LockSurface => c"kylver-lock-inhibit-test",
        _ => c"kylver-roleless-inhibit-test",
    };
    let fd = memfd_create(name, MemfdFlags::CLOEXEC).expect("memfd");
    let file = std::fs::File::from(fd);
    file.set_len(byte_len as u64).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), byte_len as i32, qh, ());
    let buf = pool.create_buffer(
        0,
        w as i32,
        h as i32,
        stride,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    (file, pool, buf)
}

pub(super) fn check_toplevel_remapping(
    fixture: &mut Fixture,
    tl_surf: &wl_surface::WlSurface,
    inhibit_mgr: &ZwpIdleInhibitManagerV1,
    shm: &wl_shm::WlShm,
) {
    tl_surf.commit();
    fixture.pump();
    let _tl_buf1 = attach_shm(fixture, shm, tl_surf, (320, 240));
    let _tl_inh = inhibit_mgr.create_inhibitor(tl_surf, &fixture.qh, ());
    fixture.pump();
    assert_eq!(fixture.state.windows.len(), 1);
    assert!(fixture.state.idle_tracker.is_inhibited());

    // Hidden workspace -> NOT inhibited.
    fixture.state.dispatch(Action::SwitchWorkspace(2));
    assert!(!fixture.state.idle_tracker.is_inhibited());
    fixture.state.dispatch(Action::SwitchWorkspace(1));
    assert!(fixture.state.idle_tracker.is_inhibited());

    // Null-buffer unmap -> unmanaged AND NOT inhibited (role is still "xdg_toplevel").
    tl_surf.attach(None, 0, 0);
    tl_surf.commit();
    fixture.pump();
    assert!(fixture.state.windows.is_empty());
    assert!(
        !fixture.state.idle_tracker.is_inhibited(),
        "unmapped xdg_toplevel retains its role and must NOT inhibit idle"
    );

    // Remap via initial empty commit + new buffer -> re-mapped AND inhibits again.
    let cfg_before = fixture.client.xdg_configure_count;
    tl_surf.commit();
    fixture.pump();
    assert!(
        fixture.client.xdg_configure_count > cfg_before,
        "remapping unmapped toplevel must receive a fresh configure"
    );
    assert!(
        !fixture.state.idle_tracker.is_inhibited(),
        "empty remap commit before buffer attach must still not inhibit idle"
    );
    let _tl_buf2 = attach_shm(fixture, shm, tl_surf, (320, 240));
    fixture.pump();
    assert_eq!(fixture.state.windows.len(), 1);
    assert!(
        fixture.state.idle_tracker.is_inhibited(),
        "remapped xdg_toplevel on visible workspace must inhibit idle again"
    );
}

pub(super) fn check_roleless_commits(fixture: &mut Fixture, roleless_surf: &wl_surface::WlSurface) {
    fixture.pump();
    assert_eq!(fixture.state.idle_tracker.total_inhibitor_count(), 1);
    assert!(
        fixture.state.idle_tracker.is_inhibited(),
        "role-less wl_surface inhibitor (never committed) must inhibit idle while unlocked"
    );

    // 2. Empty commit on role-less wl_surface: MUST remain inhibited.
    roleless_surf.commit();
    fixture.pump();
    assert_eq!(fixture.state.idle_tracker.total_inhibitor_count(), 1);
    assert!(
        fixture.state.idle_tracker.is_inhibited(),
        "role-less wl_surface inhibitor must remain active after empty commit"
    );
}

pub(super) fn check_surface_destruction(
    fixture: &mut Fixture,
    roleless_surf2: &wl_surface::WlSurface,
) {
    fixture.pump();
    assert!(fixture.state.idle_tracker.is_inhibited());
    roleless_surf2.destroy();
    fixture.pump();
    assert!(
        !fixture.state.idle_tracker.is_inhibited(),
        "destroying a role-less wl_surface must immediately clear idle inhibition"
    );
}
