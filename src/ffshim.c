#define COBJMACROS
#include <d3d11.h>
#include "ffshim.h"

#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/avutil.h>
#include <libavutil/display.h>
#include <libavutil/error.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_d3d11va.h>
#include <libavutil/imgutils.h>
#include <libavutil/pixdesc.h>
#include <libswscale/swscale.h>

static void copy_str(char *dst, int dst_len, const char *src) {
    if (!dst || dst_len <= 0) return;
    if (!src) { dst[0] = '\0'; return; }
    snprintf(dst, (size_t)dst_len, "%s", src);
}

static void ff_err_str(int err, char *dst, int dst_len) {
    if (!dst || dst_len <= 0) return;
    av_strerror(err, dst, (size_t)dst_len);
}

static int map_color_space(enum AVColorSpace cs, int height) {
    switch (cs) {
        case AVCOL_SPC_BT709: return 0;
        case AVCOL_SPC_BT470BG:
        case AVCOL_SPC_SMPTE170M:
        case AVCOL_SPC_SMPTE240M: return 1;
        case AVCOL_SPC_BT2020_NCL:
        case AVCOL_SPC_BT2020_CL: return 2;
        default:
            return (height >= 720) ? 0 : 1;
    }
}

static int map_color_range(enum AVColorRange cr) {
    return (cr == AVCOL_RANGE_JPEG) ? 1 : 0;
}

static int normalize_rotation(double deg) {
    int r = (int)llround(deg);
    r = ((r % 360) + 360) % 360;
    if (r >= 45 && r < 135) return 90;
    if (r >= 135 && r < 225) return 180;
    if (r >= 225 && r < 315) return 270;
    return 0;
}

static int get_stream_rotation(const AVStream *st) {
    const AVPacketSideData *sd = av_packet_side_data_get(
        st->codecpar->coded_side_data,
        st->codecpar->nb_coded_side_data,
        AV_PKT_DATA_DISPLAYMATRIX
    );
    if (sd && sd->size >= 9 * sizeof(int32_t)) {
        double theta = av_display_rotation_get((const int32_t *)sd->data);
        if (isfinite(theta)) {
            return normalize_rotation(-theta);
        }
    }
    const AVDictionaryEntry *rot = av_dict_get(st->metadata, "rotate", NULL, 0);
    if (rot && rot->value) {
        return normalize_rotation(atof(rot->value));
    }
    return 0;
}

static int stream_looks_encrypted(const AVFormatContext *fmt, const AVStream *st) {
    if (av_packet_side_data_get(st->codecpar->coded_side_data, st->codecpar->nb_coded_side_data, AV_PKT_DATA_ENCRYPTION_INFO)) {
        return 1;
    }
    if (av_packet_side_data_get(st->codecpar->coded_side_data, st->codecpar->nb_coded_side_data, AV_PKT_DATA_ENCRYPTION_INIT_INFO)) {
        return 1;
    }
    const char *keys[] = { "enc_key", "encryption", "drm", "widevine", "playready", NULL };
    for (int i = 0; keys[i]; ++i) {
        if (av_dict_get(fmt->metadata, keys[i], NULL, 0) || av_dict_get(st->metadata, keys[i], NULL, 0)) {
            return 1;
        }
    }
    return 0;
}

static double rational_to_fps(AVRational r) {
    if (r.num <= 0 || r.den <= 0) return 0.0;
    double v = (double)r.num / (double)r.den;
    if (!isfinite(v) || v <= 0.1 || v > 1000.0) return 0.0;
    return v;
}

static int codec_has_d3d11_hw(const AVCodec *codec) {
    if (!codec) return 0;
    for (int i = 0;; ++i) {
        const AVCodecHWConfig *cfg = avcodec_get_hw_config(codec, i);
        if (!cfg) break;
        if ((cfg->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX) &&
            cfg->device_type == AV_HWDEVICE_TYPE_D3D11VA) {
            return 1;
        }
    }
    return 0;
}

static const AVCodec *find_preferred_decoder(enum AVCodecID codec_id, int prefer_hw) {
    if (prefer_hw) {
        /* FFmpeg registers libdav1d ahead of the native `av1` decoder, which is the one
         * that supports D3D11VA hardware acceleration. Prefer the HW-capable decoder. */
        if (codec_id == AV_CODEC_ID_AV1) {
            const AVCodec *native_av1 = avcodec_find_decoder_by_name("av1");
            if (native_av1 && codec_has_d3d11_hw(native_av1)) {
                return native_av1;
            }
        }
        const AVCodec *def = avcodec_find_decoder(codec_id);
        if (def && codec_has_d3d11_hw(def)) {
            return def;
        }
        /* Scan all registered decoders for one supporting D3D11VA. */
        void *iter = NULL;
        const AVCodec *c = NULL;
        while ((c = av_codec_iterate(&iter))) {
            if (c->id == codec_id && av_codec_is_decoder(c) && codec_has_d3d11_hw(c)) {
                return c;
            }
        }
    }
    return avcodec_find_decoder(codec_id);
}

static enum AVPixelFormat select_d3d11_fmt(AVCodecContext *ctx, const enum AVPixelFormat *fmts) {
    (void)ctx;
    for (const enum AVPixelFormat *p = fmts; *p != AV_PIX_FMT_NONE; ++p) {
        if (*p == AV_PIX_FMT_D3D11) return *p;
    }
    return AV_PIX_FMT_NONE;
}

static AVFormatContext *open_local_input_opts(
    const char *path,
    const char *probesize,
    const char *analyzeduration,
    int max_index_size,
    char *err_buf,
    int err_len
) {
    AVFormatContext *fmt = avformat_alloc_context();
    if (!fmt) {
        copy_str(err_buf, err_len, "Out of memory allocating format context.");
        return NULL;
    }
    if (max_index_size > 0) {
        fmt->max_index_size = max_index_size;
    }
    /* Restrict FFmpeg strictly to local files (no http/https/rtsp/concat/etc.). */
    AVDictionary *opts = NULL;
    av_dict_set(&opts, "protocol_whitelist", "file", 0);
    av_dict_set(&opts, "probesize", probesize, 0);
    av_dict_set(&opts, "analyzeduration", analyzeduration, 0);
    av_dict_set(&opts, "fflags", "+nobuffer", 0);

    int ret = avformat_open_input(&fmt, path, NULL, &opts);
    av_dict_free(&opts);
    if (ret < 0) {
        ff_err_str(ret, err_buf, err_len);
        avformat_free_context(fmt);
        return NULL;
    }
    return fmt;
}

static AVFormatContext *open_local_input(const char *path, char *err_buf, int err_len) {
    /* Keep probe generous so odd containers/headers still identify accurately. */
    return open_local_input_opts(path, "16000000", "5000000", 0, err_buf, err_len);
}

static AVFormatContext *open_local_playback_input(const char *path, char *err_buf, int err_len) {
    /* Tight demux probe & index caps for active local playback (avformat already probed). */
    return open_local_input_opts(path, "524288", "500000", 131072, err_buf, err_len);
}

const char *lw_ff_version_info(void) {
    return av_version_info();
}

int lw_ff_probe(const char *path, LwProbeResult *out) {
    if (!path || !out) return LW_ERR_INVALID_ARG;
    memset(out, 0, sizeof(*out));
    av_log_set_level(AV_LOG_QUIET);

    AVFormatContext *fmt = open_local_input(path, out->error, (int)sizeof(out->error));
    if (!fmt) {
        out->status = LW_ERR_FORMAT;
        return out->status;
    }

    int ret = avformat_find_stream_info(fmt, NULL);
    if (ret < 0) {
        ff_err_str(ret, out->error, (int)sizeof(out->error));
        avformat_close_input(&fmt);
        out->status = LW_ERR_FORMAT;
        return out->status;
    }

    if (fmt->iformat && fmt->iformat->name) {
        copy_str(out->container, (int)sizeof(out->container), fmt->iformat->name);
    }

    for (unsigned i = 0; i < fmt->nb_streams; ++i) {
        if (fmt->streams[i]->codecpar->codec_type == AVMEDIA_TYPE_AUDIO) {
            out->has_audio = 1;
            break;
        }
    }

    int vidx = av_find_best_stream(fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    if (vidx < 0) {
        copy_str(out->error, (int)sizeof(out->error), "File does not contain a readable video stream.");
        avformat_close_input(&fmt);
        out->status = LW_ERR_NO_VIDEO;
        return out->status;
    }

    AVStream *st = fmt->streams[vidx];
    AVCodecParameters *par = st->codecpar;
    const AVCodec *hw_codec = find_preferred_decoder(par->codec_id, 1);
    const AVCodec *sw_codec = find_preferred_decoder(par->codec_id, 0);
    const AVCodec *codec = sw_codec ? sw_codec : hw_codec;
    if (!codec) {
        copy_str(out->codec, (int)sizeof(out->codec), avcodec_get_name(par->codec_id));
        snprintf(out->error, sizeof(out->error), "No decoder available for codec '%s'.", out->codec);
        avformat_close_input(&fmt);
        out->status = LW_ERR_UNDECODABLE;
        return out->status;
    }

    copy_str(out->codec, (int)sizeof(out->codec), hw_codec ? hw_codec->name : codec->name);
    copy_str(out->codec_long, (int)sizeof(out->codec_long), hw_codec && hw_codec->long_name ? hw_codec->long_name : (codec->long_name ? codec->long_name : codec->name));
    const char *pf = av_get_pix_fmt_name((enum AVPixelFormat)par->format);
    copy_str(out->pix_fmt, (int)sizeof(out->pix_fmt), pf ? pf : "unknown");

    out->width = par->width;
    out->height = par->height;
    out->bit_rate = par->bit_rate > 0 ? par->bit_rate : fmt->bit_rate;
    out->rotation_deg = get_stream_rotation(st);
    out->color_space = map_color_space(par->color_space, par->height);
    out->color_range = map_color_range(par->color_range);
    out->hw_supported_d3d11 = codec_has_d3d11_hw(hw_codec);

    const AVPixFmtDescriptor *desc = av_pix_fmt_desc_get((enum AVPixelFormat)par->format);
    if (desc && desc->nb_components > 0) {
        out->bit_depth = desc->comp[0].depth;
    } else {
        out->bit_depth = 8;
    }

    out->r_fps = rational_to_fps(st->r_frame_rate);
    out->avg_fps = rational_to_fps(st->avg_frame_rate);
    if (out->avg_fps > 0.1 && out->r_fps > 0.1 && fabs(out->avg_fps - out->r_fps) <= 1.0) {
        out->fps = out->avg_fps;
    } else if (out->r_fps > 0.1) {
        out->fps = out->r_fps;
    } else if (out->avg_fps > 0.1) {
        out->fps = out->avg_fps;
    } else {
        out->fps = 30.0;
    }

    if (fmt->duration != AV_NOPTS_VALUE && fmt->duration > 0) {
        out->duration_sec = (double)fmt->duration / (double)AV_TIME_BASE;
    } else if (st->duration != AV_NOPTS_VALUE && st->duration > 0) {
        out->duration_sec = (double)st->duration * av_q2d(st->time_base);
    }

    if (stream_looks_encrypted(fmt, st)) {
        out->encrypted = 1;
        copy_str(out->error, (int)sizeof(out->error), "Video stream appears to be encrypted or DRM-protected.");
        avformat_close_input(&fmt);
        out->status = LW_ERR_ENCRYPTED;
        return out->status;
    }

    if (out->width <= 0 || out->height <= 0) {
        copy_str(out->error, (int)sizeof(out->error), "Invalid video dimensions.");
        avformat_close_input(&fmt);
        out->status = LW_ERR_UNDECODABLE;
        return out->status;
    }

    /* Decode-verify the first actual video frame to catch corrupt/encrypted files. */
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx) {
        avformat_close_input(&fmt);
        out->status = LW_ERR_NOMEM;
        copy_str(out->error, (int)sizeof(out->error), "Out of memory allocating codec context.");
        return out->status;
    }
    ret = avcodec_parameters_to_context(ctx, par);
    if (ret < 0 || (ret = avcodec_open2(ctx, codec, NULL)) < 0) {
        ff_err_str(ret, out->error, (int)sizeof(out->error));
        avcodec_free_context(&ctx);
        avformat_close_input(&fmt);
        out->status = LW_ERR_UNDECODABLE;
        return out->status;
    }

    AVPacket *pkt = av_packet_alloc();
    AVFrame *frame = av_frame_alloc();
    int got_frame = 0;
    int encrypted_pkt = 0;
    int packets_seen = 0;
    int decode_errors = 0;

    while (packets_seen < 120 && !got_frame) {
        int rr = av_read_frame(fmt, pkt);
        if (rr < 0) break;
        if (pkt->stream_index == vidx) {
            packets_seen++;
            if (av_packet_side_data_get(pkt->side_data, pkt->side_data_elems, AV_PKT_DATA_ENCRYPTION_INFO)) {
                encrypted_pkt = 1;
                av_packet_unref(pkt);
                break;
            }
            int sret = avcodec_send_packet(ctx, pkt);
            if (sret == 0) {
                if (avcodec_receive_frame(ctx, frame) == 0) {
                    got_frame = 1;
                    if (out->pix_fmt[0] == '\0' || strcmp(out->pix_fmt, "unknown") == 0) {
                        const char *fpf = av_get_pix_fmt_name((enum AVPixelFormat)frame->format);
                        copy_str(out->pix_fmt, (int)sizeof(out->pix_fmt), fpf ? fpf : "unknown");
                    }
                    if (out->color_space == 0 && frame->colorspace != AVCOL_SPC_UNSPECIFIED) {
                        out->color_space = map_color_space(frame->colorspace, frame->height);
                    }
                    if (frame->color_range != AVCOL_RANGE_UNSPECIFIED) {
                        out->color_range = map_color_range(frame->color_range);
                    }
                }
            } else if (sret != AVERROR(EAGAIN)) {
                decode_errors++;
            }
        }
        av_packet_unref(pkt);
    }

    if (!got_frame && !encrypted_pkt && packets_seen > 0) {
        avcodec_send_packet(ctx, NULL);
        if (avcodec_receive_frame(ctx, frame) == 0) {
            got_frame = 1;
        }
    }

    av_frame_free(&frame);
    av_packet_free(&pkt);
    avcodec_free_context(&ctx);
    avformat_close_input(&fmt);

    if (encrypted_pkt) {
        out->encrypted = 1;
        out->status = LW_ERR_ENCRYPTED;
        copy_str(out->error, (int)sizeof(out->error), "Video packets are encrypted (DRM/CENC) and cannot be played.");
        return out->status;
    }

    if (!got_frame) {
        out->status = LW_ERR_UNDECODABLE;
        if (packets_seen == 0) {
            copy_str(out->error, (int)sizeof(out->error), "Video stream contains no decodable packets (truncated or image-only).");
        } else if (decode_errors > 0) {
            copy_str(out->error, (int)sizeof(out->error), "File is corrupt or uses an unsupported/encrypted bitstream.");
        } else {
            copy_str(out->error, (int)sizeof(out->error), "Failed to decode a valid video frame from this file.");
        }
        return out->status;
    }

    out->status = LW_ERR_NONE;
    return LW_ERR_NONE;
}

struct LwDecoder {
    AVFormatContext *fmt;
    AVCodecContext *ctx;
    AVBufferRef *hw_device_ctx;
    AVPacket *pkt;
    AVFrame *frame;
    struct SwsContext *sws;
    uint8_t *bgra_buf;
    int bgra_stride;
    int bgra_w;
    int bgra_h;

    int vidx;
    int is_hw;
    char decoder_name[128];
    int width;
    int height;
    double fps;
    double duration_sec;
    int rotation_deg;
    int color_space;
    int color_range;
    AVRational time_base;
    int eof_reached;
    int draining;
    double last_pts_sec;
    double target_pts_sec; /* >= 0 while skipping frames after seek */
};

static int open_codec_ctx(
    LwDecoder *dec,
    AVStream *st,
    const AVCodec *codec,
    void *d3d11_device,
    void *d3d11_context,
    void *lock_ctx,
    void (*lock_fn)(void *),
    void (*unlock_fn)(void *),
    int use_hw,
    char *err_buf,
    int err_len
) {
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx) {
        copy_str(err_buf, err_len, "Out of memory allocating codec context.");
        return LW_ERR_NOMEM;
    }
    int ret = avcodec_parameters_to_context(ctx, st->codecpar);
    if (ret < 0) {
        ff_err_str(ret, err_buf, err_len);
        avcodec_free_context(&ctx);
        return LW_ERR_UNDECODABLE;
    }

    AVBufferRef *hw_ref = NULL;
    if (use_hw && d3d11_device && codec_has_d3d11_hw(codec)) {
        hw_ref = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA);
        if (hw_ref) {
            AVHWDeviceContext *dev_ctx = (AVHWDeviceContext *)hw_ref->data;
            AVD3D11VADeviceContext *d3d = (AVD3D11VADeviceContext *)dev_ctx->hwctx;
            d3d->device = (ID3D11Device *)d3d11_device;
            d3d->device->lpVtbl->AddRef(d3d->device);
            if (d3d11_context) {
                d3d->device_context = (ID3D11DeviceContext *)d3d11_context;
                d3d->device_context->lpVtbl->AddRef(d3d->device_context);
            }
            if (lock_fn && unlock_fn) {
                d3d->lock_ctx = lock_ctx;
                d3d->lock = lock_fn;
                d3d->unlock = unlock_fn;
            }
            if (av_hwdevice_ctx_init(hw_ref) == 0) {
                ctx->hw_device_ctx = av_buffer_ref(hw_ref);
                ctx->get_format = select_d3d11_fmt;
                /* Minimal extra surface above codec DPB for 4K60 pipelining without wasted VRAM/RAM. */
                ctx->extra_hw_frames = 1;
            } else {
                av_buffer_unref(&hw_ref);
                hw_ref = NULL;
            }
        }
    }

    if (!hw_ref) {
        ctx->thread_count = 0; /* auto threads for software decode */
    } else {
        ctx->thread_count = 1;
    }

    ret = avcodec_open2(ctx, codec, NULL);
    if (ret < 0) {
        if (hw_ref) av_buffer_unref(&hw_ref);
        ff_err_str(ret, err_buf, err_len);
        avcodec_free_context(&ctx);
        return LW_ERR_UNDECODABLE;
    }

    dec->ctx = ctx;
    dec->hw_device_ctx = hw_ref;
    dec->is_hw = (hw_ref != NULL) ? 1 : 0;
    snprintf(dec->decoder_name, sizeof(dec->decoder_name), "%s (%s)", codec->name, dec->is_hw ? "d3d11va" : "sw");
    return LW_ERR_NONE;
}

LwDecoder *lw_ff_open(
    const char *path,
    void *d3d11_device,
    void *d3d11_context,
    void *lock_ctx,
    void (*lock_fn)(void *),
    void (*unlock_fn)(void *),
    int prefer_hw,
    char *err_buf,
    int err_len
) {
    if (!path) {
        copy_str(err_buf, err_len, "Invalid file path.");
        return NULL;
    }
    av_log_set_level(AV_LOG_QUIET);

    LwDecoder *dec = (LwDecoder *)calloc(1, sizeof(LwDecoder));
    if (!dec) {
        copy_str(err_buf, err_len, "Out of memory.");
        return NULL;
    }
    dec->target_pts_sec = -1.0;

    dec->fmt = open_local_playback_input(path, err_buf, err_len);
    if (!dec->fmt) {
        free(dec);
        return NULL;
    }
    int ret = avformat_find_stream_info(dec->fmt, NULL);
    if (ret < 0) {
        ff_err_str(ret, err_buf, err_len);
        avformat_close_input(&dec->fmt);
        free(dec);
        return NULL;
    }

    int vidx = av_find_best_stream(dec->fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    if (vidx < 0) {
        copy_str(err_buf, err_len, "No video stream found.");
        avformat_close_input(&dec->fmt);
        free(dec);
        return NULL;
    }
    /* Discard audio/subtitle/data streams so FFmpeg never buffers unused packets (wallpaper is muted). */
    for (unsigned si = 0; si < dec->fmt->nb_streams; ++si) {
        if ((int)si != vidx) {
            dec->fmt->streams[si]->discard = AVDISCARD_ALL;
        }
    }
    AVStream *st = dec->fmt->streams[vidx];
    if (stream_looks_encrypted(dec->fmt, st)) {
        copy_str(err_buf, err_len, "Encrypted or DRM-protected video stream.");
        avformat_close_input(&dec->fmt);
        free(dec);
        return NULL;
    }
    const AVCodec *hw_codec = find_preferred_decoder(st->codecpar->codec_id, 1);
    const AVCodec *sw_codec = find_preferred_decoder(st->codecpar->codec_id, 0);
    if (!hw_codec && !sw_codec) {
        copy_str(err_buf, err_len, "No decoder available for this codec.");
        avformat_close_input(&dec->fmt);
        free(dec);
        return NULL;
    }

    /* Try hardware decode first if requested; fall back cleanly to software decoder. */
    int opened = LW_ERR_UNDECODABLE;
    if (prefer_hw && d3d11_device && hw_codec && codec_has_d3d11_hw(hw_codec)) {
        opened = open_codec_ctx(dec, st, hw_codec, d3d11_device, d3d11_context, lock_ctx, lock_fn, unlock_fn, 1, err_buf, err_len);
    }
    if (opened != LW_ERR_NONE && sw_codec) {
        opened = open_codec_ctx(dec, st, sw_codec, NULL, NULL, NULL, NULL, NULL, 0, err_buf, err_len);
    }
    if (opened != LW_ERR_NONE) {
        avformat_close_input(&dec->fmt);
        free(dec);
        return NULL;
    }

    dec->vidx = vidx;
    dec->time_base = st->time_base;
    dec->width = st->codecpar->width;
    dec->height = st->codecpar->height;
    dec->rotation_deg = get_stream_rotation(st);
    dec->color_space = map_color_space(st->codecpar->color_space, dec->height);
    dec->color_range = map_color_range(st->codecpar->color_range);

    double r_fps = rational_to_fps(st->r_frame_rate);
    double avg_fps = rational_to_fps(st->avg_frame_rate);
    if (avg_fps > 0.1 && r_fps > 0.1 && fabs(avg_fps - r_fps) <= 1.0) {
        dec->fps = avg_fps;
    } else if (r_fps > 0.1) {
        dec->fps = r_fps;
    } else if (avg_fps > 0.1) {
        dec->fps = avg_fps;
    } else {
        dec->fps = 30.0;
    }

    if (dec->fmt->duration != AV_NOPTS_VALUE && dec->fmt->duration > 0) {
        dec->duration_sec = (double)dec->fmt->duration / (double)AV_TIME_BASE;
    } else if (st->duration != AV_NOPTS_VALUE && st->duration > 0) {
        dec->duration_sec = (double)st->duration * av_q2d(st->time_base);
    }

    dec->pkt = av_packet_alloc();
    dec->frame = av_frame_alloc();
    if (!dec->pkt || !dec->frame) {
        lw_ff_close(dec);
        copy_str(err_buf, err_len, "Out of memory allocating packet/frame.");
        return NULL;
    }

    return dec;
}

void lw_ff_close(LwDecoder *dec) {
    if (!dec) return;
    if (dec->sws) sws_freeContext(dec->sws);
    if (dec->bgra_buf) av_free(dec->bgra_buf);
    if (dec->frame) av_frame_free(&dec->frame);
    if (dec->pkt) av_packet_free(&dec->pkt);
    if (dec->ctx) avcodec_free_context(&dec->ctx);
    if (dec->hw_device_ctx) av_buffer_unref(&dec->hw_device_ctx);
    if (dec->fmt) avformat_close_input(&dec->fmt);
    free(dec);
}

int lw_ff_is_hw(const LwDecoder *dec) { return dec ? dec->is_hw : 0; }
const char *lw_ff_decoder_name(const LwDecoder *dec) { return dec ? dec->decoder_name : ""; }
int lw_ff_width(const LwDecoder *dec) { return dec ? dec->width : 0; }
int lw_ff_height(const LwDecoder *dec) { return dec ? dec->height : 0; }
double lw_ff_fps(const LwDecoder *dec) { return dec ? dec->fps : 0.0; }
double lw_ff_duration(const LwDecoder *dec) { return dec ? dec->duration_sec : 0.0; }
int lw_ff_rotation(const LwDecoder *dec) { return dec ? dec->rotation_deg : 0; }
int lw_ff_color_space(const LwDecoder *dec) { return dec ? dec->color_space : 0; }
int lw_ff_color_range(const LwDecoder *dec) { return dec ? dec->color_range : 0; }

int lw_ff_seek(LwDecoder *dec, double target_sec) {
    if (!dec) return LW_ERR_INVALID_ARG;
    if (target_sec < 0.0) target_sec = 0.0;

    int64_t ts = (int64_t)(target_sec / av_q2d(dec->time_base));
    AVStream *st = dec->fmt->streams[dec->vidx];
    if (st->start_time != AV_NOPTS_VALUE) {
        ts += st->start_time;
    }

    int ret = av_seek_frame(dec->fmt, dec->vidx, ts, AVSEEK_FLAG_BACKWARD);
    if (ret < 0) {
        ret = av_seek_frame(dec->fmt, -1, (int64_t)(target_sec * AV_TIME_BASE), AVSEEK_FLAG_BACKWARD);
        if (ret < 0) return LW_ERR_IO;
    }
    avcodec_flush_buffers(dec->ctx);
    dec->eof_reached = 0;
    dec->draining = 0;
    dec->target_pts_sec = (target_sec > 0.05) ? target_sec : -1.0;
    return LW_ERR_NONE;
}

static int export_frame(LwDecoder *dec, AVFrame *f, LwDecodedFrame *out) {
    double pts_sec = 0.0;
    int64_t best_ts = f->best_effort_timestamp;
    if (best_ts != AV_NOPTS_VALUE) {
        AVStream *st = dec->fmt->streams[dec->vidx];
        int64_t start = (st->start_time != AV_NOPTS_VALUE) ? st->start_time : 0;
        pts_sec = (double)(best_ts - start) * av_q2d(dec->time_base);
    } else {
        pts_sec = dec->last_pts_sec + (1.0 / (dec->fps > 0.1 ? dec->fps : 30.0));
    }
    if (pts_sec < 0.0) pts_sec = 0.0;
    dec->last_pts_sec = pts_sec;

    double dur_sec = 1.0 / (dec->fps > 0.1 ? dec->fps : 30.0);
    if (f->duration > 0) {
        double d = (double)f->duration * av_q2d(dec->time_base);
        if (d > 0.001 && d < 10.0) dur_sec = d;
    }

    if (f->colorspace != AVCOL_SPC_UNSPECIFIED) {
        dec->color_space = map_color_space(f->colorspace, f->height);
    }
    if (f->color_range != AVCOL_RANGE_UNSPECIFIED) {
        dec->color_range = map_color_range(f->color_range);
    }

    memset(out, 0, sizeof(*out));
    out->width = f->width;
    out->height = f->height;
    out->color_space = dec->color_space;
    out->color_range = dec->color_range;
    out->rotation_deg = dec->rotation_deg;
    out->pts_sec = pts_sec;
    out->duration_sec = dur_sec;

    if (f->format == AV_PIX_FMT_D3D11) {
        ID3D11Texture2D *tex = (ID3D11Texture2D *)f->data[0];
        if (!tex) return LW_ERR_UNDECODABLE;
        D3D11_TEXTURE2D_DESC tdesc;
        memset(&tdesc, 0, sizeof(tdesc));
        tex->lpVtbl->GetDesc(tex, &tdesc);
        out->d3d11_texture = (void *)tex;
        out->d3d11_subresource = (uint32_t)(intptr_t)f->data[1];
        /* DXGI_FORMAT_P010 = 104, DXGI_FORMAT_NV12 = 103 */
        if (tdesc.Format == 104) {
            out->format = LW_FMT_D3D11_P010;
        } else if (tdesc.Format == 103) {
            out->format = LW_FMT_D3D11_NV12;
        } else {
            return LW_ERR_UNDECODABLE;
        }
        return LW_ERR_NONE;
    }

    /* Software fallback: convert to BGRA once into a reusable buffer. */
    if (!dec->sws || dec->bgra_w != f->width || dec->bgra_h != f->height) {
        if (dec->sws) sws_freeContext(dec->sws);
        if (dec->bgra_buf) av_free(dec->bgra_buf);
        dec->sws = sws_getContext(
            f->width, f->height, (enum AVPixelFormat)f->format,
            f->width, f->height, AV_PIX_FMT_BGRA,
            SWS_BILINEAR, NULL, NULL, NULL
        );
        if (!dec->sws) return LW_ERR_UNDECODABLE;
        dec->bgra_w = f->width;
        dec->bgra_h = f->height;
        dec->bgra_stride = f->width * 4;
        dec->bgra_buf = (uint8_t *)av_malloc((size_t)dec->bgra_stride * (size_t)f->height);
        if (!dec->bgra_buf) return LW_ERR_NOMEM;
    }
    uint8_t *dst[4] = { dec->bgra_buf, NULL, NULL, NULL };
    int dst_stride[4] = { dec->bgra_stride, 0, 0, 0 };
    sws_scale(dec->sws, (const uint8_t *const *)f->data, f->linesize, 0, f->height, dst, dst_stride);

    out->format = LW_FMT_CPU_BGRA;
    out->cpu_data = dec->bgra_buf;
    out->cpu_stride = dec->bgra_stride;
    return LW_ERR_NONE;
}

int lw_ff_next_frame(LwDecoder *dec, LwDecodedFrame *out) {
    if (!dec || !out) return LW_ERR_INVALID_ARG;

    for (;;) {
        av_frame_unref(dec->frame);
        int r = avcodec_receive_frame(dec->ctx, dec->frame);
        if (r == 0) {
            if (dec->target_pts_sec >= 0.0) {
                int64_t best_ts = dec->frame->best_effort_timestamp;
                if (best_ts != AV_NOPTS_VALUE) {
                    AVStream *st = dec->fmt->streams[dec->vidx];
                    int64_t start = (st->start_time != AV_NOPTS_VALUE) ? st->start_time : 0;
                    double p = (double)(best_ts - start) * av_q2d(dec->time_base);
                    if (p + 0.005 < dec->target_pts_sec) {
                        continue; /* skip pre-trim frames */
                    }
                }
                dec->target_pts_sec = -1.0;
            }
            return export_frame(dec, dec->frame, out);
        }
        if (r == AVERROR_EOF) {
            return LW_ERR_EOF;
        }
        if (r != AVERROR(EAGAIN)) {
            /* Ignore transient decode error packets and try next packet */
            if (dec->draining) return LW_ERR_EOF;
        }

        if (dec->eof_reached) {
            if (!dec->draining) {
                dec->draining = 1;
                avcodec_send_packet(dec->ctx, NULL);
                continue;
            }
            return LW_ERR_EOF;
        }

        int pr = av_read_frame(dec->fmt, dec->pkt);
        if (pr < 0) {
            dec->eof_reached = 1;
            dec->draining = 1;
            avcodec_send_packet(dec->ctx, NULL);
            continue;
        }
        if (dec->pkt->stream_index == dec->vidx) {
            int sret = avcodec_send_packet(dec->ctx, dec->pkt);
            av_packet_unref(dec->pkt);
            if (sret < 0 && sret != AVERROR(EAGAIN)) {
                /* Skip bad packet and keep going */
                continue;
            }
        } else {
            av_packet_unref(dec->pkt);
        }
    }
}
