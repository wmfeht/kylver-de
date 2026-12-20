// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn check_reuse(
    ctx: &VulkanHostContext,
    cache: &mut SinglePixelTextureCache,
    c1: [u8; 4],
) {
    let gen_1 = {
        let tex = cache.get_or_create(ctx, c1).expect("create c1");
        assert_eq!(tex.width(), 1);
        assert_eq!(tex.height(), 1);
        assert!(!tex.is_dmabuf());
        assert_eq!(readback_texture_bytes(ctx, tex.texture(), 1, 1), c1);
        tex.generation()
    };

    // Deduplication: requesting `c1` again returns the exact same generation.
    let gen_1_again = cache
        .get_or_create(ctx, c1)
        .expect("cached c1")
        .generation();
    assert_eq!(gen_1_again, gen_1);
    assert_eq!(cache.len(), 1);
}

pub(super) fn check_capacity(
    ctx: &VulkanHostContext,
    cache: &mut SinglePixelTextureCache,
    c1: [u8; 4],
) {
    // Insert 3 more distinct colors into capacity-3 cache => oldest (`c1`) must be evicted.
    let c2 = [10, 20, 30, 255];
    let c3 = [40, 50, 60, 255];
    let c4 = [70, 80, 90, 200];
    let _ = cache.get_or_create(ctx, c2).expect("create c2");
    let _ = cache.get_or_create(ctx, c3).expect("create c3");
    assert_eq!(cache.len(), 3);
    let _ = cache.get_or_create(ctx, c4).expect("create c4");
    assert_eq!(cache.len(), 3);
    assert!(cache.get(c1).is_none(), "oldest entry must be evicted");
    assert!(cache.get(c2).is_some());
    assert!(cache.get(c3).is_some());
    assert!(cache.get(c4).is_some());
}

pub(super) fn check_displaced_color(ctx: &VulkanHostContext, cache: &mut SinglePixelTextureCache) {
    // Third distinct color must displace oldest `[1, 2, 3, 255]`.
    let (_, evicted_2) = cache
        .get_or_create_with_evicted(ctx, [7, 8, 9, 255])
        .expect("insert color 2");
    assert_eq!(evicted_2, Some([1, 2, 3, 255]));
    assert_eq!(cache.len(), 2);
    assert!(cache.get([1, 2, 3, 255]).is_none());
    assert!(cache.get([7, 8, 9, 255]).is_some());
}
