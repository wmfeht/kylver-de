/* SPDX-License-Identifier: MIT */
#define _POSIX_C_SOURCE 200809L

#include "libav_shim.h"

#include <errno.h>
#include <math.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include <libavcodec/avcodec.h>
#include <libavcodec/packet.h>
#include <libavfilter/avfilter.h>
#include <libavfilter/buffersink.h>
#include <libavfilter/buffersrc.h>
#include <libavformat/avformat.h>
#include <libavutil/audio_fifo.h>
#include <libavutil/avutil.h>
#include <libavutil/channel_layout.h>
#include <libavutil/dict.h>
#include <libavutil/error.h>
#include <libavutil/frame.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_drm.h>
#include <libavutil/imgutils.h>
#include <libavutil/mastering_display_metadata.h>
#include <libavutil/opt.h>
#include <libavutil/pixfmt.h>
#include <libswresample/swresample.h>

#define KYLVER_HAVE_VULKAN_VIDEO (LIBAVCODEC_VERSION_INT >= AV_VERSION_INT(61, 19, 100))
#define KYLVER_AUDIO_SAMPLE_RATE 48000
#define KYLVER_AUDIO_CHANNELS 2
#define KYLVER_KEYFRAME_INTERVAL_US 2000000LL

struct KylverRecCtx {
    AVFormatContext *fmt_ctx;
    AVStream *vstream;
    AVStream *astream;
    AVCodecContext *vcodec_ctx;
    AVCodecContext *acodec_ctx;
    AVBufferRef *hw_device_ref;
    AVBufferRef *hw_frames_ref;
    AVFilterGraph *filter_graph;
    AVFilterContext *buffersrc_ctx;
    AVFilterContext *buffersink_ctx;
    SwrContext *swr_ctx;
    AVAudioFifo *audio_fifo;
    AVFrame *last_frame;
    AVPacket *pkt;
    enum AVPixelFormat sw_input_pix_fmt;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    int32_t is_hdr10;
    int32_t is_vaapi;
    int32_t is_vulkan;
    int32_t has_audio;
    int32_t has_hdr_metadata;
    int32_t header_written;
    int32_t is_mp4;
    KylverRecHdrMetadata hdr_metadata;
    int64_t last_video_pts_us;
    int64_t last_keyframe_pts_us;
    int64_t audio_samples_emitted;
};

static void set_err(char *err_buf, uint32_t err_cap, const char *fmt, ...) {
    if (!err_buf || err_cap == 0) {
        return;
    }
    va_list args;
    va_start(args, fmt);
    vsnprintf(err_buf, err_cap, fmt, args);
    va_end(args);
}

static void set_av_err(char *err_buf, uint32_t err_cap, const char *prefix, int av_err) {
    char msg[AV_ERROR_MAX_STRING_SIZE];
    av_strerror(av_err, msg, sizeof(msg));
    set_err(err_buf, err_cap, "%s: %s", prefix, msg);
}

static float clamp_f(float v, float lo, float hi) {
    if (v < lo) {
        return lo;
    }
    if (v > hi) {
        return hi;
    }
    return v;
}

static int ends_with(const char *s, const char *suffix) {
    if (!s || !suffix) {
        return 0;
    }
    size_t slen = strlen(s);
    size_t suflen = strlen(suffix);
    return slen >= suflen && strcmp(s + slen - suflen, suffix) == 0;
}

static enum AVPixelFormat mem_format_to_av(int32_t fmt) {
    switch (fmt) {
    case KYLVER_REC_FMT_NV12:
        return AV_PIX_FMT_NV12;
    case KYLVER_REC_FMT_P010:
        return AV_PIX_FMT_P010LE;
    case KYLVER_REC_FMT_XRGB8888:
        return AV_PIX_FMT_BGR0;
    case KYLVER_REC_FMT_XBGR2101010:
    case KYLVER_REC_FMT_MEMFD_XBGR2101010:
        return AV_PIX_FMT_X2BGR10LE;
    case KYLVER_REC_FMT_MEMFD_ABGR8888:
        return AV_PIX_FMT_RGBA;
    default:
        return AV_PIX_FMT_NONE;
    }
}

static enum AVPixelFormat drm_fourcc_to_av(uint32_t fourcc) {
    switch (fourcc) {
    case MKTAG('N', 'V', '1', '2'):
        return AV_PIX_FMT_NV12;
    case MKTAG('P', '0', '1', '0'):
        return AV_PIX_FMT_P010LE;
    case MKTAG('X', 'R', '2', '4'):
        return AV_PIX_FMT_BGR0;
    case MKTAG('X', 'B', '3', '0'):
        return AV_PIX_FMT_X2BGR10LE;
    case MKTAG('A', 'B', '2', '4'):
        return AV_PIX_FMT_RGBA;
    default:
        return AV_PIX_FMT_NONE;
    }
}

static void fill_mastering_metadata(AVMasteringDisplayMetadata *md, const KylverRecHdrMetadata *m) {
    for (int i = 0; i < 3; i++) {
        md->display_primaries[i][0] = av_make_q((int)lroundf(clamp_f(m->primaries[i][0], 0.0f, 1.0f) * 50000.0f), 50000);
        md->display_primaries[i][1] = av_make_q((int)lroundf(clamp_f(m->primaries[i][1], 0.0f, 1.0f) * 50000.0f), 50000);
    }
    md->white_point[0] = av_make_q((int)lroundf(clamp_f(m->white_point[0], 0.0f, 1.0f) * 50000.0f), 50000);
    md->white_point[1] = av_make_q((int)lroundf(clamp_f(m->white_point[1], 0.0f, 1.0f) * 50000.0f), 50000);
    float peak = clamp_f(m->display_peak_nits, 100.0f, 10000.0f);
    float min_l = clamp_f(m->display_min_nits, 0.0f, 10.0f);
    md->max_luminance = av_make_q((int)lroundf(peak * 10000.0f), 10000);
    md->min_luminance = av_make_q((int)lroundf(min_l * 10000.0f), 10000);
    md->has_primaries = 1;
    md->has_luminance = 1;
}

static void fill_cll_metadata(AVContentLightMetadata *cll, const KylverRecHdrMetadata *m) {
    float peak = clamp_f(m->display_peak_nits, 100.0f, 10000.0f);
    float fall = clamp_f(m->max_fall_nits, 0.0f, peak);
    cll->MaxCLL = (unsigned int)lroundf(peak);
    cll->MaxFALL = (unsigned int)lroundf(fall);
}

static int attach_stream_side_data(
    AVStream *st,
    enum AVPacketSideDataType type,
    const void *src,
    size_t size
) {
#if LIBAVCODEC_VERSION_INT >= AV_VERSION_INT(60, 29, 100)
    AVPacketSideData *sd = av_packet_side_data_new(
        &st->codecpar->coded_side_data,
        &st->codecpar->nb_coded_side_data,
        type,
        size,
        0
    );
    if (!sd) {
        return AVERROR(ENOMEM);
    }
    memcpy(sd->data, src, size);
    return 0;
#else
    uint8_t *copy = av_malloc(size);
    if (!copy) {
        return AVERROR(ENOMEM);
    }
    memcpy(copy, src, size);
    int ret = av_stream_add_side_data(st, type, copy, size);
    if (ret < 0) {
        av_free(copy);
    }
    return ret;
#endif
}

static int attach_stream_hdr_side_data(AVStream *st, const KylverRecHdrMetadata *m) {
    AVMasteringDisplayMetadata *md = av_mastering_display_metadata_alloc();
    if (!md) {
        return AVERROR(ENOMEM);
    }
    fill_mastering_metadata(md, m);
    int ret = attach_stream_side_data(st, AV_PKT_DATA_MASTERING_DISPLAY_METADATA, md, sizeof(*md));
    av_free(md);
    if (ret < 0) {
        return ret;
    }

    size_t cll_size = 0;
    AVContentLightMetadata *cll = av_content_light_metadata_alloc(&cll_size);
    if (!cll) {
        return AVERROR(ENOMEM);
    }
    fill_cll_metadata(cll, m);
    ret = attach_stream_side_data(st, AV_PKT_DATA_CONTENT_LIGHT_LEVEL, cll, cll_size);
    av_free(cll);
    return ret;
}

static int attach_frame_hdr_side_data(AVFrame *frame, const KylverRecHdrMetadata *m) {
    av_frame_remove_side_data(frame, AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
    AVMasteringDisplayMetadata *md = av_mastering_display_metadata_create_side_data(frame);
    if (!md) {
        return AVERROR(ENOMEM);
    }
    fill_mastering_metadata(md, m);

    av_frame_remove_side_data(frame, AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);
    AVContentLightMetadata *cll = av_content_light_metadata_create_side_data(frame);
    if (!cll) {
        return AVERROR(ENOMEM);
    }
    fill_cll_metadata(cll, m);
    return 0;
}

static void format_x265_hdr_params(const KylverRecHdrMetadata *m, char *out, size_t cap) {
    int rx = (int)lroundf(clamp_f(m->primaries[0][0], 0.0f, 1.0f) * 50000.0f);
    int ry = (int)lroundf(clamp_f(m->primaries[0][1], 0.0f, 1.0f) * 50000.0f);
    int gx = (int)lroundf(clamp_f(m->primaries[1][0], 0.0f, 1.0f) * 50000.0f);
    int gy = (int)lroundf(clamp_f(m->primaries[1][1], 0.0f, 1.0f) * 50000.0f);
    int bx = (int)lroundf(clamp_f(m->primaries[2][0], 0.0f, 1.0f) * 50000.0f);
    int by = (int)lroundf(clamp_f(m->primaries[2][1], 0.0f, 1.0f) * 50000.0f);
    int wx = (int)lroundf(clamp_f(m->white_point[0], 0.0f, 1.0f) * 50000.0f);
    int wy = (int)lroundf(clamp_f(m->white_point[1], 0.0f, 1.0f) * 50000.0f);
    float peak = clamp_f(m->display_peak_nits, 100.0f, 10000.0f);
    float min_l = clamp_f(m->display_min_nits, 0.0f, 10.0f);
    float fall = clamp_f(m->max_fall_nits, 0.0f, peak);
    snprintf(
        out,
        cap,
        "hdr-opt=1:repeat-headers=1:master-display=G(%d,%d)B(%d,%d)R(%d,%d)WP(%d,%d)L(%d,%d):max-cll=%u,%u",
        gx,
        gy,
        bx,
        by,
        rx,
        ry,
        wx,
        wy,
        (int)lroundf(peak * 10000.0f),
        (int)lroundf(min_l * 10000.0f),
        (unsigned int)lroundf(peak),
        (unsigned int)lroundf(fall)
    );
}

static int drain_encoder_packets(
    KylverRecCtx *ctx,
    AVCodecContext *codec_ctx,
    AVStream *stream,
    int is_video,
    char *err_buf,
    uint32_t err_cap
) {
    for (;;) {
        int ret = avcodec_receive_packet(codec_ctx, ctx->pkt);
        if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) {
            return 0;
        }
        if (ret < 0) {
            set_av_err(err_buf, err_cap, "avcodec_receive_packet failed", ret);
            return ret;
        }
        int is_key = is_video && (ctx->pkt->flags & AV_PKT_FLAG_KEY);
        av_packet_rescale_ts(ctx->pkt, codec_ctx->time_base, stream->time_base);
        ctx->pkt->stream_index = stream->index;
        ret = av_interleaved_write_frame(ctx->fmt_ctx, ctx->pkt);
        av_packet_unref(ctx->pkt);
        if (ret < 0) {
            set_av_err(err_buf, err_cap, "av_interleaved_write_frame failed", ret);
            return ret;
        }
        if (is_key && ctx->fmt_ctx->pb) {
            avio_flush(ctx->fmt_ctx->pb);
        }
    }
}

static int send_video_frame_and_drain(
    KylverRecCtx *ctx,
    AVFrame *frame,
    int force_keyframe,
    char *err_buf,
    uint32_t err_cap
) {
    int64_t pts = frame->pts;
    if (ctx->last_video_pts_us >= 0 && pts <= ctx->last_video_pts_us) {
        pts = ctx->last_video_pts_us + 1;
    }
    frame->pts = pts;
    int emit_key = force_keyframe || ctx->last_keyframe_pts_us < 0
        || (pts - ctx->last_keyframe_pts_us) >= KYLVER_KEYFRAME_INTERVAL_US;
    if (emit_key) {
        frame->pict_type = AV_PICTURE_TYPE_I;
#ifdef AV_FRAME_FLAG_KEY
        frame->flags |= AV_FRAME_FLAG_KEY;
#endif
        if (ctx->is_hdr10 && ctx->has_hdr_metadata) {
            int sd_ret = attach_frame_hdr_side_data(frame, &ctx->hdr_metadata);
            if (sd_ret < 0) {
                set_av_err(err_buf, err_cap, "failed to attach HDR10 frame side data", sd_ret);
                return sd_ret;
            }
        }
        ctx->last_keyframe_pts_us = pts;
    } else {
        frame->pict_type = AV_PICTURE_TYPE_NONE;
    }

    int ret = avcodec_send_frame(ctx->vcodec_ctx, frame);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "avcodec_send_frame failed", ret);
        return ret;
    }
    ctx->last_video_pts_us = pts;

    if (!ctx->last_frame) {
        ctx->last_frame = av_frame_alloc();
    }
    if (ctx->last_frame) {
        av_frame_unref(ctx->last_frame);
        (void)av_frame_ref(ctx->last_frame, frame);
    }

    return drain_encoder_packets(ctx, ctx->vcodec_ctx, ctx->vstream, 1, err_buf, err_cap);
}

static int open_hw_context(
    KylverRecCtx *ctx,
    const KylverRecOpenConfig *cfg,
    char *err_buf,
    uint32_t err_cap
) {
    if (ctx->is_vaapi) {
        if (!cfg->render_node_path || cfg->render_node_path[0] == '\0') {
            set_err(err_buf, err_cap, "VA-API encoder requires a render node path");
            return AVERROR(EINVAL);
        }
        int ret = av_hwdevice_ctx_create(
            &ctx->hw_device_ref,
            AV_HWDEVICE_TYPE_VAAPI,
            cfg->render_node_path,
            NULL,
            0
        );
        if (ret < 0) {
            set_av_err(err_buf, err_cap, "failed to create VA-API device context", ret);
            return ret;
        }
        ctx->hw_frames_ref = av_hwframe_ctx_alloc(ctx->hw_device_ref);
        if (!ctx->hw_frames_ref) {
            set_err(err_buf, err_cap, "failed to allocate VA-API hwframe context");
            return AVERROR(ENOMEM);
        }
        AVHWFramesContext *frames = (AVHWFramesContext *)ctx->hw_frames_ref->data;
        frames->format = AV_PIX_FMT_VAAPI;
        frames->sw_format = mem_format_to_av(cfg->input_format);
        if (frames->sw_format == AV_PIX_FMT_NONE) {
            frames->sw_format = cfg->is_hdr10 ? AV_PIX_FMT_P010LE : AV_PIX_FMT_NV12;
        }
        frames->width = (int)cfg->width;
        frames->height = (int)cfg->height;
        frames->initial_pool_size = 8;
        ret = av_hwframe_ctx_init(ctx->hw_frames_ref);
        if (ret < 0) {
            set_av_err(err_buf, err_cap, "failed to initialize VA-API hwframe context", ret);
            return ret;
        }
        ctx->vcodec_ctx->pix_fmt = AV_PIX_FMT_VAAPI;
        ctx->vcodec_ctx->hw_frames_ctx = av_buffer_ref(ctx->hw_frames_ref);
        return ctx->vcodec_ctx->hw_frames_ctx ? 0 : AVERROR(ENOMEM);
    }

    if (ctx->is_vulkan) {
#if KYLVER_HAVE_VULKAN_VIDEO
        int ret = av_hwdevice_ctx_create(
            &ctx->hw_device_ref,
            AV_HWDEVICE_TYPE_VULKAN,
            cfg->render_node_path,
            NULL,
            0
        );
        if (ret < 0) {
            set_av_err(err_buf, err_cap, "failed to create Vulkan device context", ret);
            return ret;
        }
        ctx->hw_frames_ref = av_hwframe_ctx_alloc(ctx->hw_device_ref);
        if (!ctx->hw_frames_ref) {
            set_err(err_buf, err_cap, "failed to allocate Vulkan hwframe context");
            return AVERROR(ENOMEM);
        }
        AVHWFramesContext *frames = (AVHWFramesContext *)ctx->hw_frames_ref->data;
        frames->format = AV_PIX_FMT_VULKAN;
        frames->sw_format = cfg->is_hdr10 ? AV_PIX_FMT_P010LE : AV_PIX_FMT_NV12;
        frames->width = (int)cfg->width;
        frames->height = (int)cfg->height;
        frames->initial_pool_size = 8;
        ret = av_hwframe_ctx_init(ctx->hw_frames_ref);
        if (ret < 0) {
            set_av_err(err_buf, err_cap, "failed to initialize Vulkan hwframe context", ret);
            return ret;
        }
        ctx->vcodec_ctx->pix_fmt = AV_PIX_FMT_VULKAN;
        ctx->vcodec_ctx->hw_frames_ctx = av_buffer_ref(ctx->hw_frames_ref);
        return ctx->vcodec_ctx->hw_frames_ctx ? 0 : AVERROR(ENOMEM);
#else
        set_err(err_buf, err_cap, "Vulkan Video requires libavcodec >= 61.19.100 (FFmpeg 7.1+)");
        return AVERROR(ENOSYS);
#endif
    }

    return 0;
}

static int setup_filter_graph(
    KylverRecCtx *ctx,
    const KylverRecOpenConfig *cfg,
    char *err_buf,
    uint32_t err_cap
) {
    ctx->filter_graph = avfilter_graph_alloc();
    if (!ctx->filter_graph) {
        set_err(err_buf, err_cap, "failed to allocate AVFilterGraph");
        return AVERROR(ENOMEM);
    }
    const AVFilter *buffersrc = avfilter_get_by_name("buffer");
    const AVFilter *buffersink = avfilter_get_by_name("buffersink");
    if (!buffersrc || !buffersink) {
        set_err(err_buf, err_cap, "missing libavfilter buffer/buffersink");
        return AVERROR_FILTER_NOT_FOUND;
    }

    char src_args[256];
    snprintf(
        src_args,
        sizeof(src_args),
        "video_size=%ux%u:pix_fmt=%d:time_base=1/1000000:pixel_aspect=1/1",
        cfg->width,
        cfg->height,
        (int)ctx->sw_input_pix_fmt
    );
    int ret = avfilter_graph_create_filter(&ctx->buffersrc_ctx, buffersrc, "in", src_args, NULL, ctx->filter_graph);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "failed to create buffersrc", ret);
        return ret;
    }
    ret = avfilter_graph_create_filter(&ctx->buffersink_ctx, buffersink, "out", NULL, NULL, ctx->filter_graph);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "failed to create buffersink", ret);
        return ret;
    }

    char filter_desc[192];
    if (cfg->is_hdr10) {
        if (ctx->sw_input_pix_fmt == AV_PIX_FMT_P010LE) {
            snprintf(filter_desc, sizeof(filter_desc), "format=yuv420p10le");
        } else {
            snprintf(filter_desc, sizeof(filter_desc), "scale=out_color_matrix=bt2020:out_range=tv,format=yuv420p10le");
        }
    } else if (ctx->sw_input_pix_fmt == AV_PIX_FMT_NV12) {
        snprintf(filter_desc, sizeof(filter_desc), "format=yuv420p");
    } else {
        snprintf(filter_desc, sizeof(filter_desc), "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p");
    }

    AVFilterInOut *inputs = avfilter_inout_alloc();
    AVFilterInOut *outputs = avfilter_inout_alloc();
    if (!inputs || !outputs) {
        avfilter_inout_free(&inputs);
        avfilter_inout_free(&outputs);
        set_err(err_buf, err_cap, "failed to allocate filter endpoints");
        return AVERROR(ENOMEM);
    }
    outputs->name = av_strdup("in");
    outputs->filter_ctx = ctx->buffersrc_ctx;
    outputs->pad_idx = 0;
    outputs->next = NULL;

    inputs->name = av_strdup("out");
    inputs->filter_ctx = ctx->buffersink_ctx;
    inputs->pad_idx = 0;
    inputs->next = NULL;

    ret = avfilter_graph_parse_ptr(ctx->filter_graph, filter_desc, &inputs, &outputs, NULL);
    avfilter_inout_free(&inputs);
    avfilter_inout_free(&outputs);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "failed to parse filter graph", ret);
        return ret;
    }
    ret = avfilter_graph_config(ctx->filter_graph, NULL);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "failed to configure filter graph", ret);
        return ret;
    }
    return 0;
}

static int setup_video_stream(
    KylverRecCtx *ctx,
    const KylverRecOpenConfig *cfg,
    char *err_buf,
    uint32_t err_cap
) {
    const AVCodec *vcodec = avcodec_find_encoder_by_name(cfg->encoder_name);
    if (!vcodec) {
        set_err(err_buf, err_cap, "video encoder '%s' not found", cfg->encoder_name);
        return AVERROR_ENCODER_NOT_FOUND;
    }
    ctx->vstream = avformat_new_stream(ctx->fmt_ctx, vcodec);
    if (!ctx->vstream) {
        set_err(err_buf, err_cap, "failed to allocate video AVStream");
        return AVERROR(ENOMEM);
    }
    ctx->vcodec_ctx = avcodec_alloc_context3(vcodec);
    if (!ctx->vcodec_ctx) {
        set_err(err_buf, err_cap, "failed to allocate video AVCodecContext");
        return AVERROR(ENOMEM);
    }

    ctx->vcodec_ctx->width = (int)cfg->width;
    ctx->vcodec_ctx->height = (int)cfg->height;
    ctx->vcodec_ctx->time_base = av_make_q(1, 1000000);
    ctx->vcodec_ctx->framerate = av_make_q((int)cfg->fps, 1);
    ctx->vcodec_ctx->gop_size = (int)(cfg->fps * 2);
    ctx->vcodec_ctx->max_b_frames = 0;
    ctx->vstream->time_base = av_make_q(1, 1000000);

    if (cfg->is_hdr10) {
        ctx->vcodec_ctx->color_primaries = AVCOL_PRI_BT2020;
        ctx->vcodec_ctx->color_trc = AVCOL_TRC_SMPTE2084;
        ctx->vcodec_ctx->colorspace = AVCOL_SPC_BT2020_NCL;
        ctx->vcodec_ctx->color_range = AVCOL_RANGE_MPEG;
    } else {
        ctx->vcodec_ctx->color_primaries = AVCOL_PRI_BT709;
        ctx->vcodec_ctx->color_trc = AVCOL_TRC_IEC61966_2_1;
        ctx->vcodec_ctx->colorspace = AVCOL_SPC_BT709;
        ctx->vcodec_ctx->color_range = AVCOL_RANGE_MPEG;
    }

    if (ctx->fmt_ctx->oformat->flags & AVFMT_GLOBALHEADER) {
        ctx->vcodec_ctx->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
    }

    AVDictionary *codec_opts = NULL;
    if (ctx->is_vaapi || ctx->is_vulkan) {
        int hw_ret = open_hw_context(ctx, cfg, err_buf, err_cap);
        if (hw_ret < 0) {
            return hw_ret;
        }
        av_dict_set(&codec_opts, "qp", "22", 0);
    } else {
        ctx->sw_input_pix_fmt = mem_format_to_av(cfg->input_format);
        if (ctx->sw_input_pix_fmt == AV_PIX_FMT_NONE) {
            set_err(err_buf, err_cap, "unsupported software input format %d", cfg->input_format);
            return AVERROR(EINVAL);
        }
        ctx->vcodec_ctx->pix_fmt = cfg->is_hdr10 ? AV_PIX_FMT_YUV420P10LE : AV_PIX_FMT_YUV420P;
        av_dict_set(&codec_opts, "preset", "veryfast", 0);
        av_dict_set(&codec_opts, "crf", "20", 0);
        if (strcmp(cfg->encoder_name, "libx265") == 0 && cfg->is_hdr10 && cfg->has_hdr_metadata) {
            char x265_params[256];
            format_x265_hdr_params(&cfg->hdr_metadata, x265_params, sizeof(x265_params));
            av_dict_set(&codec_opts, "x265-params", x265_params, 0);
        }
        int fg_ret = setup_filter_graph(ctx, cfg, err_buf, err_cap);
        if (fg_ret < 0) {
            av_dict_free(&codec_opts);
            return fg_ret;
        }
    }

    int ret = avcodec_open2(ctx->vcodec_ctx, vcodec, &codec_opts);
    av_dict_free(&codec_opts);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "failed to open video encoder", ret);
        return ret;
    }

    ret = avcodec_parameters_from_context(ctx->vstream->codecpar, ctx->vcodec_ctx);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "failed to copy video codecpar", ret);
        return ret;
    }
    ctx->vstream->codecpar->color_primaries = ctx->vcodec_ctx->color_primaries;
    ctx->vstream->codecpar->color_trc = ctx->vcodec_ctx->color_trc;
    ctx->vstream->codecpar->color_space = ctx->vcodec_ctx->colorspace;
    ctx->vstream->codecpar->color_range = ctx->vcodec_ctx->color_range;
    if (cfg->is_hdr10 && vcodec->id == AV_CODEC_ID_HEVC) {
        ctx->vstream->codecpar->codec_tag = MKTAG('h', 'v', 'c', '1');
    }
    if (cfg->is_hdr10 && cfg->has_hdr_metadata) {
        ret = attach_stream_hdr_side_data(ctx->vstream, &cfg->hdr_metadata);
        if (ret < 0) {
            set_av_err(err_buf, err_cap, "failed to attach HDR10 stream side data", ret);
            return ret;
        }
    }
    return 0;
}

static int setup_audio_stream(KylverRecCtx *ctx, char *err_buf, uint32_t err_cap) {
    const AVCodec *acodec = avcodec_find_encoder(AV_CODEC_ID_AAC);
    if (!acodec) {
        set_err(err_buf, err_cap, "AAC encoder not found");
        return AVERROR_ENCODER_NOT_FOUND;
    }
    ctx->astream = avformat_new_stream(ctx->fmt_ctx, acodec);
    if (!ctx->astream) {
        set_err(err_buf, err_cap, "failed to allocate audio AVStream");
        return AVERROR(ENOMEM);
    }
    ctx->acodec_ctx = avcodec_alloc_context3(acodec);
    if (!ctx->acodec_ctx) {
        set_err(err_buf, err_cap, "failed to allocate audio AVCodecContext");
        return AVERROR(ENOMEM);
    }

    ctx->acodec_ctx->sample_rate = KYLVER_AUDIO_SAMPLE_RATE;
    ctx->acodec_ctx->bit_rate = 192000;
    ctx->acodec_ctx->time_base = av_make_q(1, KYLVER_AUDIO_SAMPLE_RATE);
    ctx->acodec_ctx->sample_fmt = AV_SAMPLE_FMT_FLTP;
    AVChannelLayout stereo = AV_CHANNEL_LAYOUT_STEREO;
    int ret = av_channel_layout_copy(&ctx->acodec_ctx->ch_layout, &stereo);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "failed to copy stereo channel layout", ret);
        return ret;
    }
    if (ctx->fmt_ctx->oformat->flags & AVFMT_GLOBALHEADER) {
        ctx->acodec_ctx->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
    }
    ret = avcodec_open2(ctx->acodec_ctx, acodec, NULL);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "failed to open AAC encoder", ret);
        return ret;
    }
    ctx->astream->time_base = av_make_q(1, KYLVER_AUDIO_SAMPLE_RATE);
    ret = avcodec_parameters_from_context(ctx->astream->codecpar, ctx->acodec_ctx);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "failed to copy audio codecpar", ret);
        return ret;
    }

    ret = swr_alloc_set_opts2(
        &ctx->swr_ctx,
        &stereo,
        ctx->acodec_ctx->sample_fmt,
        KYLVER_AUDIO_SAMPLE_RATE,
        &stereo,
        AV_SAMPLE_FMT_FLT,
        KYLVER_AUDIO_SAMPLE_RATE,
        0,
        NULL
    );
    if (ret < 0 || !ctx->swr_ctx) {
        set_av_err(err_buf, err_cap, "swr_alloc_set_opts2 failed", ret);
        return ret < 0 ? ret : AVERROR(ENOMEM);
    }
    ret = swr_init(ctx->swr_ctx);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "swr_init failed", ret);
        return ret;
    }
    int frame_size = ctx->acodec_ctx->frame_size > 0 ? ctx->acodec_ctx->frame_size : 1024;
    ctx->audio_fifo = av_audio_fifo_alloc(ctx->acodec_ctx->sample_fmt, KYLVER_AUDIO_CHANNELS, frame_size * 4);
    if (!ctx->audio_fifo) {
        set_err(err_buf, err_cap, "failed to allocate AVAudioFifo");
        return AVERROR(ENOMEM);
    }
    return 0;
}

static void free_drm_desc(void *opaque, uint8_t *data) {
    (void)opaque;
    AVDRMFrameDescriptor *desc = (AVDRMFrameDescriptor *)data;
    if (!desc) {
        return;
    }
    for (int i = 0; i < desc->nb_objects; i++) {
        if (desc->objects[i].fd >= 0) {
            close(desc->objects[i].fd);
        }
    }
    av_free(desc);
}

static int drain_audio_fifo(KylverRecCtx *ctx, int flush_partial, char *err_buf, uint32_t err_cap) {
    int frame_size = ctx->acodec_ctx->frame_size > 0 ? ctx->acodec_ctx->frame_size : 1024;
    while (av_audio_fifo_size(ctx->audio_fifo) >= frame_size
           || (flush_partial && av_audio_fifo_size(ctx->audio_fifo) > 0)) {
        int available = av_audio_fifo_size(ctx->audio_fifo);
        int nb = available < frame_size ? available : frame_size;
        AVFrame *aframe = av_frame_alloc();
        if (!aframe) {
            set_err(err_buf, err_cap, "failed to allocate audio AVFrame");
            return AVERROR(ENOMEM);
        }
        aframe->nb_samples = frame_size;
        aframe->format = ctx->acodec_ctx->sample_fmt;
        aframe->sample_rate = KYLVER_AUDIO_SAMPLE_RATE;
        int ret = av_channel_layout_copy(&aframe->ch_layout, &ctx->acodec_ctx->ch_layout);
        if (ret >= 0) {
            ret = av_frame_get_buffer(aframe, 0);
        }
        if (ret < 0) {
            av_frame_free(&aframe);
            set_av_err(err_buf, err_cap, "failed to allocate audio frame buffers", ret);
            return ret;
        }
        if (nb < frame_size) {
            av_samples_set_silence(
                aframe->data,
                nb,
                frame_size - nb,
                KYLVER_AUDIO_CHANNELS,
                ctx->acodec_ctx->sample_fmt
            );
        }
        int read = av_audio_fifo_read(ctx->audio_fifo, (void **)aframe->data, nb);
        if (read < nb) {
            av_frame_free(&aframe);
            set_err(err_buf, err_cap, "AVAudioFifo read underrun");
            return AVERROR_EXTERNAL;
        }
        aframe->pts = ctx->audio_samples_emitted;
        ctx->audio_samples_emitted += nb;
        ret = avcodec_send_frame(ctx->acodec_ctx, aframe);
        av_frame_free(&aframe);
        if (ret < 0) {
            set_av_err(err_buf, err_cap, "audio avcodec_send_frame failed", ret);
            return ret;
        }
        ret = drain_encoder_packets(ctx, ctx->acodec_ctx, ctx->astream, 0, err_buf, err_cap);
        if (ret < 0) {
            return ret;
        }
    }
    return 0;
}

int kylver_rec_probe_encoder(const char *encoder_name, const char *render_node_path) {
    if (!encoder_name || encoder_name[0] == '\0') {
        return 0;
    }
    if (!avcodec_find_encoder_by_name(encoder_name)) {
        return 0;
    }
    if (ends_with(encoder_name, "_vaapi")) {
        if (!render_node_path || render_node_path[0] == '\0') {
            return 0;
        }
        AVBufferRef *hw = NULL;
        int ret = av_hwdevice_ctx_create(&hw, AV_HWDEVICE_TYPE_VAAPI, render_node_path, NULL, 0);
        if (ret >= 0) {
            av_buffer_unref(&hw);
            return 1;
        }
        return 0;
    }
    if (ends_with(encoder_name, "_vulkan")) {
#if KYLVER_HAVE_VULKAN_VIDEO
        AVBufferRef *hw = NULL;
        int ret = av_hwdevice_ctx_create(&hw, AV_HWDEVICE_TYPE_VULKAN, render_node_path, NULL, 0);
        if (ret >= 0) {
            av_buffer_unref(&hw);
            return 1;
        }
#endif
        return 0;
    }
    return 1;
}

int kylver_rec_vulkan_video_compiled_in(void) {
    return KYLVER_HAVE_VULKAN_VIDEO ? 1 : 0;
}

int kylver_rec_libavcodec_version_major(void) {
    return LIBAVCODEC_VERSION_MAJOR;
}

int kylver_rec_libavcodec_version_minor(void) {
    return LIBAVCODEC_VERSION_MINOR;
}

int kylver_rec_libavcodec_version_micro(void) {
    return LIBAVCODEC_VERSION_MICRO;
}

KylverRecCtx *kylver_rec_open(const KylverRecOpenConfig *cfg, char *err_buf, uint32_t err_cap) {
    if (!cfg || !cfg->output_path || !cfg->encoder_name) {
        set_err(err_buf, err_cap, "missing output_path or encoder_name");
        return NULL;
    }
    if (cfg->width < 2 || cfg->height < 2 || (cfg->width & 1U) || (cfg->height & 1U)) {
        set_err(err_buf, err_cap, "video dimensions must be even and >= 2x2");
        return NULL;
    }

    KylverRecCtx *ctx = calloc(1, sizeof(*ctx));
    if (!ctx) {
        set_err(err_buf, err_cap, "out of memory allocating recorder context");
        return NULL;
    }
    ctx->width = cfg->width;
    ctx->height = cfg->height;
    ctx->fps = cfg->fps > 0 ? cfg->fps : 60;
    ctx->is_hdr10 = cfg->is_hdr10;
    ctx->is_vaapi = ends_with(cfg->encoder_name, "_vaapi");
    ctx->is_vulkan = ends_with(cfg->encoder_name, "_vulkan");
    ctx->has_audio = cfg->has_audio;
    ctx->has_hdr_metadata = cfg->has_hdr_metadata;
    ctx->hdr_metadata = cfg->hdr_metadata;
    ctx->last_video_pts_us = -1;
    ctx->last_keyframe_pts_us = -1;
    ctx->sw_input_pix_fmt = AV_PIX_FMT_NONE;

    ctx->pkt = av_packet_alloc();
    if (!ctx->pkt) {
        set_err(err_buf, err_cap, "failed to allocate AVPacket");
        kylver_rec_close(ctx);
        return NULL;
    }

    int ret = avformat_alloc_output_context2(&ctx->fmt_ctx, NULL, NULL, cfg->output_path);
    if (ret < 0 || !ctx->fmt_ctx) {
        ret = avformat_alloc_output_context2(&ctx->fmt_ctx, NULL, "mp4", cfg->output_path);
    }
    if (ret < 0 || !ctx->fmt_ctx) {
        set_av_err(err_buf, err_cap, "failed to allocate AVFormatContext", ret);
        kylver_rec_close(ctx);
        return NULL;
    }
    ctx->fmt_ctx->max_interleave_delta = 0;
    const char *fmt_name = ctx->fmt_ctx->oformat->name ? ctx->fmt_ctx->oformat->name : "";
    ctx->is_mp4 = (strstr(fmt_name, "mp4") != NULL || strstr(fmt_name, "mov") != NULL);

    if (setup_video_stream(ctx, cfg, err_buf, err_cap) < 0) {
        kylver_rec_close(ctx);
        return NULL;
    }
    if (ctx->has_audio && setup_audio_stream(ctx, err_buf, err_cap) < 0) {
        kylver_rec_close(ctx);
        return NULL;
    }

    if (!(ctx->fmt_ctx->oformat->flags & AVFMT_NOFILE)) {
        ret = avio_open(&ctx->fmt_ctx->pb, cfg->output_path, AVIO_FLAG_WRITE);
        if (ret < 0) {
            set_av_err(err_buf, err_cap, "failed to open output file", ret);
            kylver_rec_close(ctx);
            return NULL;
        }
    }

    AVDictionary *mux_opts = NULL;
    if (ctx->is_mp4) {
        av_dict_set(&mux_opts, "movflags", "frag_keyframe+empty_moov+default_base_moof", 0);
    }
    ret = avformat_write_header(ctx->fmt_ctx, &mux_opts);
    av_dict_free(&mux_opts);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "avformat_write_header failed", ret);
        kylver_rec_close(ctx);
        return NULL;
    }
    ctx->header_written = 1;
    return ctx;
}

int kylver_rec_push_mem_frame(
    KylverRecCtx *ctx,
    const KylverRecPlane *planes,
    uint32_t num_planes,
    int64_t pts_us,
    char *err_buf,
    uint32_t err_cap
) {
    if (!ctx || !planes || num_planes == 0) {
        set_err(err_buf, err_cap, "invalid memory frame arguments");
        return AVERROR(EINVAL);
    }
    if (!ctx->buffersrc_ctx || !ctx->buffersink_ctx) {
        set_err(err_buf, err_cap, "memory frame pushed to hardware-only context");
        return AVERROR(EINVAL);
    }

    AVFrame *src = av_frame_alloc();
    if (!src) {
        set_err(err_buf, err_cap, "failed to allocate source AVFrame");
        return AVERROR(ENOMEM);
    }
    src->format = (int)ctx->sw_input_pix_fmt;
    src->width = (int)ctx->width;
    src->height = (int)ctx->height;
    src->color_primaries = ctx->vcodec_ctx->color_primaries;
    src->color_trc = ctx->vcodec_ctx->color_trc;
    src->colorspace = ctx->vcodec_ctx->colorspace;
    src->color_range = (ctx->sw_input_pix_fmt == AV_PIX_FMT_NV12 || ctx->sw_input_pix_fmt == AV_PIX_FMT_P010LE)
        ? AVCOL_RANGE_MPEG
        : AVCOL_RANGE_JPEG;
    src->pts = pts_us;

    int ret = av_frame_get_buffer(src, 32);
    if (ret < 0) {
        av_frame_free(&src);
        set_av_err(err_buf, err_cap, "failed to allocate source frame buffer", ret);
        return ret;
    }

    for (uint32_t p = 0; p < num_planes && p < 4; p++) {
        if (!planes[p].data) {
            av_frame_free(&src);
            set_err(err_buf, err_cap, "null plane data pointer");
            return AVERROR(EINVAL);
        }
        int plane_h = (p == 0) ? (int)ctx->height : (int)(ctx->height / 2);
        int row_bytes = av_image_get_linesize(ctx->sw_input_pix_fmt, (int)ctx->width, (int)p);
        if (row_bytes <= 0 || (uint32_t)row_bytes > planes[p].stride) {
            av_frame_free(&src);
            set_err(err_buf, err_cap, "plane %u stride %u too small", p, planes[p].stride);
            return AVERROR(EINVAL);
        }
        uint64_t required_bytes = (uint64_t)planes[p].stride * (uint64_t)(plane_h - 1) + (uint64_t)row_bytes;
        if ((uint64_t)planes[p].size < required_bytes) {
            av_frame_free(&src);
            set_err(err_buf, err_cap, "plane %u size %u smaller than required %llu", p, planes[p].size, (unsigned long long)required_bytes);
            return AVERROR(EINVAL);
        }
        av_image_copy_plane(
            src->data[p],
            src->linesize[p],
            planes[p].data,
            (int)planes[p].stride,
            row_bytes,
            plane_h
        );
    }

    ret = av_buffersrc_add_frame_flags(ctx->buffersrc_ctx, src, 0);
    av_frame_free(&src);
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "av_buffersrc_add_frame_flags failed", ret);
        return ret;
    }

    for (;;) {
        AVFrame *filtered = av_frame_alloc();
        if (!filtered) {
            set_err(err_buf, err_cap, "failed to allocate filtered AVFrame");
            return AVERROR(ENOMEM);
        }
        ret = av_buffersink_get_frame(ctx->buffersink_ctx, filtered);
        if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) {
            av_frame_free(&filtered);
            return 0;
        }
        if (ret < 0) {
            av_frame_free(&filtered);
            set_av_err(err_buf, err_cap, "av_buffersink_get_frame failed", ret);
            return ret;
        }
        filtered->color_primaries = ctx->vcodec_ctx->color_primaries;
        filtered->color_trc = ctx->vcodec_ctx->color_trc;
        filtered->colorspace = ctx->vcodec_ctx->colorspace;
        filtered->color_range = ctx->vcodec_ctx->color_range;
        ret = send_video_frame_and_drain(ctx, filtered, 0, err_buf, err_cap);
        av_frame_free(&filtered);
        if (ret < 0) {
            return ret;
        }
    }
}

int kylver_rec_push_dmabuf_frame(
    KylverRecCtx *ctx,
    const KylverRecDmaBufFrame *frame,
    char *err_buf,
    uint32_t err_cap
) {
    if (!ctx || !frame || frame->num_planes == 0 || frame->num_planes > AV_DRM_MAX_PLANES) {
        set_err(err_buf, err_cap, "invalid DMA-BUF frame descriptor");
        return AVERROR(EINVAL);
    }
    if (!ctx->hw_frames_ref) {
        set_err(err_buf, err_cap, "DMA-BUF frame pushed without hardware context");
        return AVERROR(EINVAL);
    }
    if (drm_fourcc_to_av(frame->drm_fourcc) == AV_PIX_FMT_NONE) {
        set_err(err_buf, err_cap, "unsupported DMA-BUF fourcc 0x%x", frame->drm_fourcc);
        return AVERROR(EINVAL);
    }

    AVDRMFrameDescriptor *desc = av_mallocz(sizeof(*desc));
    if (!desc) {
        set_err(err_buf, err_cap, "failed to allocate AVDRMFrameDescriptor");
        return AVERROR(ENOMEM);
    }
    for (int i = 0; i < AV_DRM_MAX_PLANES; i++) {
        desc->objects[i].fd = -1;
    }

    desc->nb_layers = 1;
    desc->layers[0].format = frame->drm_fourcc;
    desc->layers[0].nb_planes = (int)frame->num_planes;

    int orig_fds[AV_DRM_MAX_PLANES] = {-1, -1, -1, -1};
    for (uint32_t p = 0; p < frame->num_planes; p++) {
        int obj_idx = -1;
        for (int o = 0; o < desc->nb_objects; o++) {
            if (frame->fds[p] == orig_fds[o]) {
                obj_idx = o;
                break;
            }
        }
        if (obj_idx < 0) {
            int dup_fd = dup(frame->fds[p]);
            if (dup_fd < 0) {
                free_drm_desc(NULL, (uint8_t *)desc);
                set_err(err_buf, err_cap, "dup(dmabuf fd) failed: %s", strerror(errno));
                return AVERROR(errno);
            }
            obj_idx = desc->nb_objects++;
            orig_fds[obj_idx] = frame->fds[p];
            desc->objects[obj_idx].fd = dup_fd;
            desc->objects[obj_idx].size = (size_t)frame->total_size;
            desc->objects[obj_idx].format_modifier = frame->modifier;
        }
        desc->layers[0].planes[p].object_index = obj_idx;
        desc->layers[0].planes[p].offset = (ptrdiff_t)frame->offsets[p];
        desc->layers[0].planes[p].pitch = (ptrdiff_t)frame->strides[p];
    }

    AVFrame *drm_frame = av_frame_alloc();
    if (!drm_frame) {
        free_drm_desc(NULL, (uint8_t *)desc);
        set_err(err_buf, err_cap, "failed to allocate DRM AVFrame");
        return AVERROR(ENOMEM);
    }
    drm_frame->format = AV_PIX_FMT_DRM_PRIME;
    drm_frame->width = (int)ctx->width;
    drm_frame->height = (int)ctx->height;
    drm_frame->data[0] = (uint8_t *)desc;
    drm_frame->buf[0] = av_buffer_create((uint8_t *)desc, sizeof(*desc), free_drm_desc, NULL, 0);
    if (!drm_frame->buf[0]) {
        av_frame_free(&drm_frame);
        free_drm_desc(NULL, (uint8_t *)desc);
        set_err(err_buf, err_cap, "failed to wrap AVDRMFrameDescriptor");
        return AVERROR(ENOMEM);
    }

    AVFrame *hw_frame = av_frame_alloc();
    if (!hw_frame) {
        av_frame_free(&drm_frame);
        set_err(err_buf, err_cap, "failed to allocate hardware AVFrame");
        return AVERROR(ENOMEM);
    }
    hw_frame->format = ctx->is_vaapi ? AV_PIX_FMT_VAAPI : AV_PIX_FMT_VULKAN;
    hw_frame->width = (int)ctx->width;
    hw_frame->height = (int)ctx->height;
    hw_frame->hw_frames_ctx = av_buffer_ref(ctx->hw_frames_ref);

    int ret = av_hwframe_map(hw_frame, drm_frame, AV_HWFRAME_MAP_READ);
#if KYLVER_HAVE_VULKAN_VIDEO
    if (ret < 0 && ctx->is_vulkan) {
        AVFrame *copy_frame = av_frame_alloc();
        if (copy_frame && av_hwframe_get_buffer(ctx->hw_frames_ref, copy_frame, 0) >= 0) {
            int xfer = av_hwframe_transfer_data(copy_frame, drm_frame, 0);
            if (xfer >= 0) {
                av_frame_free(&hw_frame);
                hw_frame = copy_frame;
                ret = 0;
            } else {
                av_frame_free(&copy_frame);
            }
        } else {
            av_frame_free(&copy_frame);
        }
    }
#endif
    av_frame_free(&drm_frame);
    if (ret < 0) {
        av_frame_free(&hw_frame);
        set_av_err(err_buf, err_cap, "av_hwframe_map failed for DMA-BUF", ret);
        return ret;
    }

    hw_frame->pts = frame->pts_us;
    hw_frame->color_primaries = ctx->vcodec_ctx->color_primaries;
    hw_frame->color_trc = ctx->vcodec_ctx->color_trc;
    hw_frame->colorspace = ctx->vcodec_ctx->colorspace;
    hw_frame->color_range = ctx->vcodec_ctx->color_range;
    ret = send_video_frame_and_drain(ctx, hw_frame, 0, err_buf, err_cap);
    av_frame_free(&hw_frame);
    return ret;
}

int kylver_rec_push_audio_f32le(
    KylverRecCtx *ctx,
    const float *samples,
    uint32_t num_frames,
    int64_t pts_us,
    int32_t drift_compensation_samples,
    char *err_buf,
    uint32_t err_cap
) {
    (void)pts_us;
    if (!ctx || !ctx->has_audio || !ctx->swr_ctx || !ctx->audio_fifo) {
        return 0;
    }
    if (!samples || num_frames == 0) {
        return 0;
    }

    if (drift_compensation_samples != 0) {
        (void)swr_set_compensation(ctx->swr_ctx, drift_compensation_samples, KYLVER_AUDIO_SAMPLE_RATE);
    }

    int out_cap = (int)num_frames + abs(drift_compensation_samples) + 64;
    uint8_t **converted = NULL;
    int converted_linesize = 0;
    int ret = av_samples_alloc_array_and_samples(
        &converted,
        &converted_linesize,
        KYLVER_AUDIO_CHANNELS,
        out_cap,
        ctx->acodec_ctx->sample_fmt,
        0
    );
    if (ret < 0) {
        set_av_err(err_buf, err_cap, "failed to allocate resample buffer", ret);
        return ret;
    }

    const uint8_t *in_data[1] = {(const uint8_t *)samples};
    int out_samples = swr_convert(ctx->swr_ctx, converted, out_cap, in_data, (int)num_frames);
    if (out_samples < 0) {
        av_freep(&converted[0]);
        av_freep(&converted);
        set_av_err(err_buf, err_cap, "swr_convert failed", out_samples);
        return out_samples;
    }

    if (out_samples > 0) {
        int cur_size = av_audio_fifo_size(ctx->audio_fifo);
        ret = av_audio_fifo_realloc(ctx->audio_fifo, cur_size + out_samples);
        if (ret < 0) {
            av_freep(&converted[0]);
            av_freep(&converted);
            set_av_err(err_buf, err_cap, "av_audio_fifo_realloc failed", ret);
            return ret;
        }
        if (av_audio_fifo_write(ctx->audio_fifo, (void **)converted, out_samples) < out_samples) {
            av_freep(&converted[0]);
            av_freep(&converted);
            set_err(err_buf, err_cap, "av_audio_fifo_write short write");
            return AVERROR_EXTERNAL;
        }
    }
    av_freep(&converted[0]);
    av_freep(&converted);
    return drain_audio_fifo(ctx, 0, err_buf, err_cap);
}

int kylver_rec_flush_heartbeat(
    KylverRecCtx *ctx,
    int64_t pts_us,
    char *err_buf,
    uint32_t err_cap
) {
    if (!ctx || !ctx->last_frame) {
        return 0;
    }
    AVFrame *dup = av_frame_clone(ctx->last_frame);
    if (!dup) {
        set_err(err_buf, err_cap, "failed to clone last video frame for heartbeat");
        return AVERROR(ENOMEM);
    }
    dup->pts = pts_us;
    int ret = send_video_frame_and_drain(ctx, dup, 1, err_buf, err_cap);
    av_frame_free(&dup);
    return ret;
}

int kylver_rec_finish(
    KylverRecCtx *ctx,
    int64_t final_pts_us,
    char *err_buf,
    uint32_t err_cap
) {
    if (!ctx || !ctx->fmt_ctx) {
        return 0;
    }
    int ret = 0;
    if (ctx->last_frame && final_pts_us > ctx->last_video_pts_us) {
        AVFrame *tail = av_frame_clone(ctx->last_frame);
        if (tail) {
            tail->pts = final_pts_us;
            ret = send_video_frame_and_drain(ctx, tail, 0, err_buf, err_cap);
            av_frame_free(&tail);
            if (ret < 0) {
                return ret;
            }
        }
    }
    if (ctx->vcodec_ctx) {
        ret = avcodec_send_frame(ctx->vcodec_ctx, NULL);
        if (ret < 0 && ret != AVERROR_EOF) {
            set_av_err(err_buf, err_cap, "failed to flush video encoder", ret);
            return ret;
        }
        ret = drain_encoder_packets(ctx, ctx->vcodec_ctx, ctx->vstream, 1, err_buf, err_cap);
        if (ret < 0) {
            return ret;
        }
    }
    if (ctx->has_audio && ctx->acodec_ctx && ctx->audio_fifo) {
        ret = drain_audio_fifo(ctx, 1, err_buf, err_cap);
        if (ret < 0) {
            return ret;
        }
        ret = avcodec_send_frame(ctx->acodec_ctx, NULL);
        if (ret < 0 && ret != AVERROR_EOF) {
            set_av_err(err_buf, err_cap, "failed to flush audio encoder", ret);
            return ret;
        }
        ret = drain_encoder_packets(ctx, ctx->acodec_ctx, ctx->astream, 0, err_buf, err_cap);
        if (ret < 0) {
            return ret;
        }
    }
    if (ctx->header_written) {
        ret = av_write_trailer(ctx->fmt_ctx);
        if (ret < 0) {
            set_av_err(err_buf, err_cap, "av_write_trailer failed", ret);
            return ret;
        }
        ctx->header_written = 0;
    }
    return 0;
}

void kylver_rec_close(KylverRecCtx *ctx) {
    if (!ctx) {
        return;
    }
    if (ctx->last_frame) {
        av_frame_free(&ctx->last_frame);
    }
    if (ctx->pkt) {
        av_packet_free(&ctx->pkt);
    }
    if (ctx->audio_fifo) {
        av_audio_fifo_free(ctx->audio_fifo);
        ctx->audio_fifo = NULL;
    }
    if (ctx->swr_ctx) {
        swr_free(&ctx->swr_ctx);
    }
    if (ctx->filter_graph) {
        avfilter_graph_free(&ctx->filter_graph);
        ctx->buffersrc_ctx = NULL;
        ctx->buffersink_ctx = NULL;
    }
    if (ctx->vcodec_ctx) {
        avcodec_free_context(&ctx->vcodec_ctx);
    }
    if (ctx->acodec_ctx) {
        avcodec_free_context(&ctx->acodec_ctx);
    }
    if (ctx->hw_frames_ref) {
        av_buffer_unref(&ctx->hw_frames_ref);
    }
    if (ctx->hw_device_ref) {
        av_buffer_unref(&ctx->hw_device_ref);
    }
    if (ctx->fmt_ctx) {
        if (ctx->fmt_ctx->pb && !(ctx->fmt_ctx->oformat->flags & AVFMT_NOFILE)) {
            avio_closep(&ctx->fmt_ctx->pb);
        }
        avformat_free_context(ctx->fmt_ctx);
        ctx->fmt_ctx = NULL;
    }
    free(ctx);
}
