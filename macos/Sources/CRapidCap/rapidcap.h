// C surface of crates/ffi. Every char* returned is JSON owned by Rust: free it
// with rc_free. Failures are {"error": "..."}.
#pragma once
#include <stdbool.h>
#include <stdint.h>

typedef struct Recording Recording;

void rc_free(char *text);
char *rc_load(void);
char *rc_save_settings(const char *json);
char *rc_screenshot(int32_t x, int32_t y, uint32_t width, uint32_t height,
                    const char *process_name);
Recording *rc_record_start(uint32_t kind, int32_t x, int32_t y, uint32_t width,
                           uint32_t height, char **error_out);
char *rc_record_pause(Recording *recording);
char *rc_record_resume(Recording *recording);
char *rc_record_stop(Recording *recording);
void rc_record_cancel(Recording *recording);
char *rc_recording_paths(bool gif);
char *rc_encode_gif(const char *source, const char *gif);
char *rc_microphones(void);
char *rc_hold_frozen(const uint8_t *bgra, uint32_t stride, int32_t x, int32_t y,
                     uint32_t width, uint32_t height);
void rc_release_frozen(void);
char *rc_set_last_region(const char *display, int32_t x, int32_t y, uint32_t width,
                         uint32_t height);
char *rc_copy_file(const char *path);
// audio and mic are null or a track recorded beside the video; two are mixed.
char *rc_mux_audio(const char *video, const char *audio, double audio_seconds,
                   const char *mic, double mic_seconds);
// {"path": "<stem>-trimmed[-n].<ext>"}: from..to seconds of an MP4 or GIF.
char *rc_save_trimmed(const char *source, double from, double to);
// Pixel ruler over top-down BGRA: {"left","right","top","bottom"} inclusive,
// the same-colour run through (x, y); outer also crosses the stopping band.
char *rc_measure(const uint8_t *bgra, uint32_t stride, uint32_t width, uint32_t height,
                 uint32_t x, uint32_t y, bool outer);
// Editor: annotations_json is a JSON array of rapidcap_capture::Annotation,
// beautify_json a Beautify object. rc_render_file writes `out` (null: the
// core's <stem>-edited.png); rc_render_preview writes a new temp PNG. Both answer
// {"path": "..."} or {"error": "..."}.
char *rc_render_file(const char *source, const char *annotations_json, const char *beautify_json, const char *out);
char *rc_render_preview(const char *source, const char *annotations_json, const char *beautify_json);
// {"missing": "..."}: characters of text the render font cannot draw.
char *rc_missing_glyphs(const char *text);
// {"path": "..."}: where Save writes for `path` (<stem>-edited.png).
char *rc_edited_path(const char *path);
