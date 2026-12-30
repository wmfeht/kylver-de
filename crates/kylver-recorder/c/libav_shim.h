/* SPDX-License-Identifier: MIT */
#ifndef KYLVER_LIBAV_SHIM_H
#define KYLVER_LIBAV_SHIM_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct KylverRecCtx KylverRecCtx;

enum KylverRecPixelFormat {
    KYLVER_REC_FMT_NV12 = 1,
    KYLVER_REC_FMT_P010 = 2,
    KYLVER_REC_FMT_XRGB8888 = 3,
    KYLVER_REC_FMT_XBGR2101010 = 4,
    KYLVER_REC_FMT_MEMFD_ABGR8888 = 5,
    KYLVER_REC_FMT_MEMFD_XBGR2101010 = 6,
};

typedef struct KylverRecHdrMetadata {
    float display_peak_nits;
    float display_min_nits;
    float max_fall_nits;
    float primaries[3][2];
    float white_point[2];
} KylverRecHdrMetadata;

typedef struct KylverRecOpenConfig {
    const char *output_path;
    const char *encoder_name;
    const char *render_node_path;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    int32_t is_hdr10;
    int32_t has_audio;
    int32_t input_format;
    int32_t has_hdr_metadata;
    KylverRecHdrMetadata hdr_metadata;
} KylverRecOpenConfig;

typedef struct KylverRecPlane {
    const uint8_t *data;
    uint32_t stride;
    uint32_t offset;
    uint32_t size;
} KylverRecPlane;

typedef struct KylverRecDmaBufFrame {
    int32_t fds[4];
    uint32_t offsets[4];
    uint32_t strides[4];
    uint32_t num_planes;
    uint32_t drm_fourcc;
    uint64_t modifier;
    uint64_t total_size;
    int64_t pts_us;
} KylverRecDmaBufFrame;

int kylver_rec_probe_encoder(const char *encoder_name, const char *render_node_path);
int kylver_rec_vulkan_video_compiled_in(void);
int kylver_rec_libavcodec_version_major(void);
int kylver_rec_libavcodec_version_minor(void);
int kylver_rec_libavcodec_version_micro(void);

KylverRecCtx *kylver_rec_open(const KylverRecOpenConfig *cfg, char *err_buf, uint32_t err_cap);
int kylver_rec_push_mem_frame(
    KylverRecCtx *ctx,
    const KylverRecPlane *planes,
    uint32_t num_planes,
    int64_t pts_us,
    char *err_buf,
    uint32_t err_cap
);
int kylver_rec_push_dmabuf_frame(
    KylverRecCtx *ctx,
    const KylverRecDmaBufFrame *frame,
    char *err_buf,
    uint32_t err_cap
);
int kylver_rec_push_audio_f32le(
    KylverRecCtx *ctx,
    const float *samples,
    uint32_t num_frames,
    int64_t pts_us,
    int32_t drift_compensation_samples,
    char *err_buf,
    uint32_t err_cap
);
int kylver_rec_flush_heartbeat(
    KylverRecCtx *ctx,
    int64_t pts_us,
    char *err_buf,
    uint32_t err_cap
);
int kylver_rec_finish(
    KylverRecCtx *ctx,
    int64_t final_pts_us,
    char *err_buf,
    uint32_t err_cap
);
void kylver_rec_close(KylverRecCtx *ctx);

#ifdef __cplusplus
}
#endif

#endif
