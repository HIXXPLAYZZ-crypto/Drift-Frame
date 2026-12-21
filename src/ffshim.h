#ifndef LW_FFSHIM_H
#define LW_FFSHIM_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define LW_ERR_NONE          0
#define LW_ERR_IO           -1
#define LW_ERR_FORMAT       -2
#define LW_ERR_NO_VIDEO     -3
#define LW_ERR_ENCRYPTED    -4
#define LW_ERR_UNDECODABLE  -5
#define LW_ERR_EOF          -6
#define LW_ERR_AGAIN        -7
#define LW_ERR_NOMEM        -8
#define LW_ERR_INVALID_ARG  -9

#define LW_FMT_NONE   0
#define LW_FMT_D3D11_NV12 1
#define LW_FMT_D3D11_P010 2
#define LW_FMT_CPU_BGRA   3

typedef struct LwProbeResult {
    int status;
    char error[256];
    char container[64];
    char codec[64];
    char codec_long[128];
    char pix_fmt[64];
    int width;
    int height;
    int bit_depth;
    int rotation_deg;
    double fps;
    double r_fps;
    double avg_fps;
    double duration_sec;
    int64_t bit_rate;
    int has_audio;
    int encrypted;
    int hw_supported_d3d11;
    int color_space;   /* 0=bt709, 1=bt601, 2=bt2020 */
    int color_range;   /* 0=limited, 1=full */
} LwProbeResult;

typedef struct LwDecodedFrame {
    int format;             /* LW_FMT_* */
    int width;
    int height;
    int color_space;        /* 0=bt709, 1=bt601, 2=bt2020 */
    int color_range;        /* 0=limited, 1=full */
    int rotation_deg;
    double pts_sec;
    double duration_sec;
    /* Valid when format == LW_FMT_D3D11_NV12 or LW_FMT_D3D11_P010 */
    void *d3d11_texture;
    uint32_t d3d11_subresource;
    /* Valid when format == LW_FMT_CPU_BGRA */
    const uint8_t *cpu_data;
    int cpu_stride;
} LwDecodedFrame;

typedef struct LwDecoder LwDecoder;

int lw_ff_probe(const char *path, LwProbeResult *out);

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
);

void lw_ff_close(LwDecoder *dec);

int lw_ff_is_hw(const LwDecoder *dec);
const char *lw_ff_decoder_name(const LwDecoder *dec);
int lw_ff_width(const LwDecoder *dec);
int lw_ff_height(const LwDecoder *dec);
double lw_ff_fps(const LwDecoder *dec);
double lw_ff_duration(const LwDecoder *dec);
int lw_ff_rotation(const LwDecoder *dec);
int lw_ff_color_space(const LwDecoder *dec);
int lw_ff_color_range(const LwDecoder *dec);

/* Seeks to target timestamp in seconds (backward keyframe) and decodes forward until
 * pts >= target_sec (or EOF). */
int lw_ff_seek(LwDecoder *dec, double target_sec);

/* Decodes the next video frame. Valid until next call to lw_ff_next_frame, lw_ff_seek, or lw_ff_close.
 * Returns LW_ERR_NONE on success, LW_ERR_EOF at end of stream, or negative error code. */
int lw_ff_next_frame(LwDecoder *dec, LwDecodedFrame *out);

/* Return a short readable FFmpeg version string. */
const char *lw_ff_version_info(void);

#ifdef __cplusplus
}
#endif

#endif
