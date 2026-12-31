#ifndef ISCRCPY_H
#define ISCRCPY_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct IscrcpyHandle IscrcpyHandle;

typedef struct IscrcpyFrameInfo {
    uint32_t width;
    uint32_t height;
    uint64_t seq;
    double   fps;
    size_t   data_len;
} IscrcpyFrameInfo;

/* Video backend modes for iscrcpy_connect */
#define ISCRCPY_VIDEO_AUTO        0  /* CoreDevice (iOS 27+) -> QuickTime pure-USB (iOS 17-26) */
#define ISCRCPY_VIDEO_COREDEVICE  1  /* Native pure-USB HEVC RTP on iOS 27+ */
#define ISCRCPY_VIDEO_AIRPLAY     2  /* Opt-in LAN 60fps H.264 AirPlay receiver */
#define ISCRCPY_VIDEO_USB_AGENT   3  /* Optional pure-USB ReplayKit Broadcast Extension */
#define ISCRCPY_VIDEO_SCREENSHOT  4  /* Pure-USB DVT screenshot fallback (~4 FPS) */
#define ISCRCPY_VIDEO_QUICKTIME   5  /* Pure-USB QuickTime CMIO 60fps H.264 (zero AirPlay) */

/* List connected iOS devices as UTF-8 JSON array. Free with iscrcpy_free_string(). */
char* iscrcpy_list_devices_json(void);
void  iscrcpy_free_string(char* ptr);

/* Connect to USB iOS device. Returns NULL on failure. */
IscrcpyHandle* iscrcpy_connect(
    const char* udid,
    int         video_mode,
    const char* airplay_name,
    int         auto_mirror
);
void iscrcpy_disconnect(IscrcpyHandle* handle);

/* Normalized touch / gesture APIs (x, y in [0.0, 1.0], contact id in 0..4). Returns 0 on success. */
int iscrcpy_tap(IscrcpyHandle* handle, float x, float y);
int iscrcpy_touch_down(IscrcpyHandle* handle, uint8_t id, float x, float y);
int iscrcpy_touch_move(IscrcpyHandle* handle, uint8_t id, float x, float y);
int iscrcpy_touch_up(IscrcpyHandle* handle, uint8_t id, float x, float y);
int iscrcpy_drag(
    IscrcpyHandle* handle,
    float x1, float y1,
    float x2, float y2,
    uint32_t steps,
    uint64_t step_delay_ms
);

/* Text & system control APIs */
int iscrcpy_input_text(IscrcpyHandle* handle, const char* utf8_text);
int iscrcpy_home(IscrcpyHandle* handle);
int iscrcpy_rotate(IscrcpyHandle* handle, int clockwise);

/* Poll latest decoded frame into caller-provided BGRA buffer.
 * Returns 1 if a newer frame was written, 0 if no new frame, < 0 on error. */
int iscrcpy_poll_frame_bgra(
    IscrcpyHandle*    handle,
    uint64_t          last_seq,
    uint8_t*          out_buf,
    size_t            out_cap,
    IscrcpyFrameInfo* out_info
);

#ifdef __cplusplus
}
#endif

#endif /* ISCRCPY_H */
