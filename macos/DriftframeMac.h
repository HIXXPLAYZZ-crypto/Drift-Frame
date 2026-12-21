#ifndef DRIFTFRAME_MAC_H
#define DRIFTFRAME_MAC_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    int ok;
    int encrypted;
    int width;
    int height;
    int rotation_deg;
    double fps;
    double duration_sec;
    int hw_supported;
    char codec[64];
    char error[256];
} DfMacProbeResult;

typedef struct {
    int active;
    int playing;
    int paused;
    int unloaded;
    int hw_accel;
    int source_width;
    int source_height;
    double source_fps;
    double duration_sec;
    double position_sec;
    double last_resume_ms;
    uint64_t loop_count;
    uint64_t dropped_frames;
    char decoder_name[64];
} DfMacMetrics;

typedef void (*DfEventCallback)(void *ctx, int event_kind, const char *detail);

/* event_kind values */
enum {
    DF_EV_FG_DESKTOP = 1,
    DF_EV_FG_SELF = 2,
    DF_EV_FG_APP = 3,
    DF_EV_LOCKED = 4,
    DF_EV_UNLOCKED = 5,
    DF_EV_SLEEP = 6,
    DF_EV_WAKE = 7,
    DF_EV_SPACE_CHANGED = 8,
    DF_EV_SCREEN_CHANGED = 9,
    DF_EV_TRAY_OPEN = 10,
    DF_EV_TRAY_TOGGLE_PAUSE = 11,
    DF_EV_TRAY_QUIT = 12,
    DF_EV_UI_APPLY_FILE = 13,
    DF_EV_UI_CHOOSE_FILE = 14,
    DF_EV_UI_TOGGLE_FIT = 15,
    DF_EV_UI_TOGGLE_PAUSE_APP = 16,
    DF_EV_UI_TOGGLE_PAUSE_LOCK = 17,
    DF_EV_UI_TOGGLE_LOGIN = 18,
    DF_EV_UI_CLEAR_HISTORY = 19,
    DF_EV_UNLOAD_TIMER_FIRED = 20,
};

int df_mac_init(DfEventCallback cb, void *ctx, int quiet);
void df_mac_run_loop(void);
void df_mac_shutdown(void);

int df_mac_attach_desktop(const char *monitor_name, char *err_buf, int err_len);
void df_mac_detach_desktop(void);

int df_mac_probe(const char *path, DfMacProbeResult *out);
int df_mac_load_video(const char *path, double trim_start, double trim_end, int fit_fill);
void df_mac_set_fit_mode(int fit_fill);
void df_mac_set_paused(int paused);
void df_mac_release_memory(void);
void df_mac_stop(void);
void df_mac_get_metrics(DfMacMetrics *out);

void df_mac_schedule_unload_timer(uint32_t delay_ms);
void df_mac_cancel_unload_timer(void);

int df_mac_login_is_enabled(void);
int df_mac_login_set_enabled(int enabled, char *err_buf, int err_len);
int df_mac_pick_video_file(char *out_path, int out_len);
void df_mac_show_ui(const char *status_line, const char *video_name, int paused, int fit_fill, int pause_app, int pause_lock, int login_on);
void df_mac_update_status(const char *status_line, int paused);
double df_mac_process_rss_mb(void);

#ifdef __cplusplus
}
#endif

#endif /* DRIFTFRAME_MAC_H */
