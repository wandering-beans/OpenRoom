#pragma once
#include <cstddef>
#include <cstdint>

struct OpenRoomAdjustments {
    float exposure, temperature, tint, raw_temperature, raw_tint;
    float sharpen, sharpen_radius, sharpen_detail, sharpen_masking;
    float noise_luma, noise_color, scale;
    uint32_t ca_auto, defringe;
    float ca_red, ca_blue, defringe_radius, defringe_threshold;
    uint32_t lens_profile;
    char lens_model[256];
};
struct OpenRoomFrame {
    uint32_t width, height, source_width, source_height;
    double temperature, green;
};
#ifdef _WIN32
#define OPENROOM_RT_API __declspec(dllexport)
#else
#define OPENROOM_RT_API
#endif
extern "C" {
using OpenRoomNefDecoder = int (*)(const char*, size_t, uint16_t*, uint32_t, uint32_t);
OPENROOM_RT_API void openroom_rt_set_nef_decoder(OpenRoomNefDecoder decoder);
OPENROOM_RT_API int openroom_rt_init(const char* data, const char* cache);
OPENROOM_RT_API void openroom_rt_set_preview_limits(int threads, int keep_wb);
OPENROOM_RT_API void* openroom_rt_open(const char* source, const float* rgba, uint32_t width, uint32_t height, uint32_t bound);
OPENROOM_RT_API void* openroom_rt_reopen(void* session, uint32_t bound);
OPENROOM_RT_API void openroom_rt_source_size(void* session, uint32_t* width, uint32_t* height);
OPENROOM_RT_API int openroom_rt_render(void* session, const OpenRoomAdjustments* adjustments, OpenRoomFrame* result);
OPENROOM_RT_API int openroom_rt_render_view(void* session, const OpenRoomAdjustments* adjustments, uint32_t bound, const uint32_t* region, OpenRoomFrame* result);
OPENROOM_RT_API int openroom_rt_copy(void* session, float* pixels, size_t count);
OPENROOM_RT_API int openroom_rt_copy_view(void* session, float* pixels, size_t count, uint32_t width, uint32_t height);
OPENROOM_RT_API void openroom_rt_close(void* session);
OPENROOM_RT_API const char* openroom_rt_camera(void* session);
// Candidate flags: distortion=1, TCA=2, vignetting=4, unique exact auto match among multiple models=8.
OPENROOM_RT_API const char* openroom_rt_lens_candidate(void* session, size_t index, unsigned* flags);
OPENROOM_RT_API int openroom_rt_camera_matched(void* session);
OPENROOM_RT_API int openroom_rt_auto_ca_supported(void* session);
OPENROOM_RT_API const char* openroom_rt_error();
OPENROOM_RT_API double openroom_rt_raster_temperature(const char* source);
}
