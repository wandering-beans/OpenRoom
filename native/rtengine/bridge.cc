#include "bridge.h"
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <future>
#include <iostream>
#include <memory>
#include <map>
#include <set>
#include <sstream>
#ifdef _WIN32
#include <locale.h>
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#else
#include <poll.h>
#endif
#include <stdexcept>
#include <vector>
#include <unistd.h>
#include <giomm/init.h>
#include <exiv2/exiv2.hpp>
#include "rtengine/rtengine.h"
#include "rtengine/rtapp.h"
#include "rtengine/improcfun.h"
#include "rtengine/imagefloat.h"
#include "rtengine/labimage.h"
#include "rtengine/curves.h"
#include "rtengine/color.h"
#include "rtengine/dcp.h"
#include "rtengine/rtlensfun.h"
#include "rtengine/rawimagesource.h"
#include "rtengine/stdimagesource.h"
#include "rtgui/options.h"
#include "preview-sharpen.h"
#ifdef _OPENMP
#include <omp.h>
#endif

#include "preview-resize.h"

using namespace rtengine;
using namespace rtengine::procparams;
namespace {
thread_local std::string last_error;
bool cache_wb = false;
#ifdef _OPENMP
int preview_threads;
struct PreviewThreads {
    const int previous = omp_get_max_threads();
    PreviewThreads() { omp_set_num_threads(preview_threads); }
    ~PreviewThreads() { omp_set_num_threads(previous); }
};
#endif

// Only the resident editor opts in. The parent sends a blank line to interrupt
// an obsolete histogram. Leave it for the worker's normal request reader.
bool overviewInterrupted() {
#ifdef _WIN32
    DWORD available = 0;
    return PeekNamedPipe(GetStdHandle(STD_INPUT_HANDLE), nullptr, 0, nullptr, &available, nullptr) && available;
#else
    pollfd input{STDIN_FILENO, POLLIN, 0};
    return poll(&input, 1, 0) > 0 && (input.revents & POLLIN);
#endif
}

#ifdef _WIN32
// Exiv2 opens narrow paths through UCRT. Keep UTF-8 local to this engine call.
class Utf8FileLocale {
    int previous_mode = _configthreadlocale(_ENABLE_PER_THREAD_LOCALE);
    std::string previous_ctype = setlocale(LC_CTYPE, nullptr);
public:
    Utf8FileLocale() { setlocale(LC_CTYPE, ".UTF8"); }
    ~Utf8FileLocale() {
        setlocale(LC_CTYPE, previous_ctype.c_str());
        _configthreadlocale(previous_mode);
    }
};
#endif

// Keep upstream diagnostic output out of the worker's framed stdout protocol.
class Diagnostics {
#ifdef _WIN32
    Utf8FileLocale file_locale;
#endif
    int saved;
public:
    Diagnostics() : saved(dup(STDOUT_FILENO)) {
        if (saved < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) throw std::runtime_error("Cannot redirect engine diagnostics");
    }
    ~Diagnostics() {
        std::cout.flush();
        fflush(stdout);
        dup2(saved, STDOUT_FILENO);
        close(saved);
    }
};

// The release build generates this lookup from the same XML files that Lensfun loads.
struct LensName {
    std::string camera, model, profile;
};
std::map<std::string, std::vector<LensName>> lens_names;
constexpr unsigned exact_auto_match = 8;

std::string name_key(const std::string& name) {
    std::string key;
    for (const unsigned char c : name) {
        if (!g_ascii_isspace(c)) key += g_ascii_tolower(c);
    }
    return key;
}

void load_lens_names(const std::string& directory) {
    lens_names.clear();
    const auto file = Glib::build_filename(directory, "lens-names.tsv");
    // Standalone callers can supply a color-only data directory with no lens database.
    if (!Glib::file_test(file, Glib::FILE_TEST_EXISTS) &&
        !Glib::file_test(Glib::build_filename(directory, "lensfun"), Glib::FILE_TEST_IS_DIR)) return;
    std::istringstream input(Glib::file_get_contents(file));
    std::string line;
    while (std::getline(input, line)) {
        std::istringstream fields(line);
        std::string key, camera, maker, model;
        if (!std::getline(fields, key, '\t') || !std::getline(fields, camera, '\t') ||
            !std::getline(fields, maker, '\t') || !std::getline(fields, model) || model.empty())
            throw std::runtime_error("Invalid Lensfun name index");
        lens_names[key].push_back({camera, model, maker + " " + model});
    }
}

class LinearSource final : public StdImageSource {
public:
    LinearSource(const float* rgba, int width, int height) {
        std::unique_ptr<Imagefloat> image(new Imagefloat(width, height));
        for (int y = 0; y < height; ++y) {
            for (int x = 0; x < width; ++x) {
                const float* pixel = rgba + (size_t(y) * width + x) * 4;
                image->r(y, x) = pixel[0] * 65535.f;
                image->g(y, x) = pixel[1] * 65535.f;
                image->b(y, x) = pixel[2] * 65535.f;
            }
        }
        img = image.release();
        idata = new FramesData("");
        wb = ColorTemp(1., 1., 1., 1., ColorTemp::DEFAULT_OBSERVER);
    }
    void convertColorSpace(Imagefloat*, const ColorManagementParams&, const ColorTemp&) override {}
};

class Session final {
public:
    struct ReleaseImage {
        void operator()(InitialImage* image) const { image->decreaseRef(); }
    };
    struct Decoded {
        std::unique_ptr<InitialImage, ReleaseImage> image;
        std::unique_ptr<LensProfParams> draft_lens;
        uint64_t revision = 0;
    };
    std::shared_ptr<Decoded> decoded;
    uint64_t revision = 0;
    InitialImage* initial;
    std::unique_ptr<Imagefloat> projection;
    PreviewProps area{0, 0, 0, 0, 1};
    RawImageSource::PreviewTiles sensor_tiles{};
    const Imagefloat* linear = nullptr;
    std::unique_ptr<Imagefloat> denoised;
    std::unique_ptr<PreviewSharpen> display_sharp, drag_sharp;
    std::array<float, 7> denoise_key{};
    std::unique_ptr<Imagefloat> detailed;
    std::array<float, 12> detail_key{};
    std::array<int, 4> detail_rect{};
    const Imagefloat* output = nullptr;
    std::unique_ptr<Imagefloat> draft;
    const Imagefloat* draft_source = nullptr;
    std::array<int, 4> draft_rect{};
    float gain = 1.f;
    float profile_gain = 1.f;
    AdobeToneCurve camera_curve;
    bool first = true;
    bool raw;
    uint32_t original_bound;
    std::array<int, 4> copy_rect{};
    bool auto_ca_supported = false;
    int source_width = 0, source_height = 0;
    ColorTemp camera_wb;
    std::string camera;
    struct Profile { std::string name; unsigned flags; };
    std::vector<Profile> lens_profiles;
    const Profile* detail_profile = nullptr;
    struct ProjectionMap {
        ImProcFunctions::LensMap coords;
        const Profile* profile = nullptr;
        std::array<int, 6> area{};
        std::array<float, 2> ca{};
    } display_map, draft_map;
    std::array<int, 2> lens_margin{};
    std::unique_ptr<Imagefloat> overview, pending_overview;
    std::unique_ptr<Imagefloat> fit_projection;
    int fit_skip = 0;
    std::array<float, 2> fit_ca{};
    std::unique_ptr<Imagefloat> zoom_projection;
    std::array<int, 4> zoom_rect{};
    std::array<float, 2> zoom_ca{};
    const Profile* overview_profile = nullptr;
    std::array<float, 12> overview_key{};
    LensProfParams profile_params;
    const LensProfParams no_profile;
    ProcParams params;
    std::unique_ptr<ProcParams> detail_settings;
    ProcParams& detailParams() {
        if (!detail_settings) detail_settings.reset(new ProcParams);
        return *detail_settings;
    }

    void find_profiles() {
        const auto* meta = initial->getMetaData();
        if (!raw || meta->getFocalLen() <= 0) return;
        const auto* db = LFDatabase::getInstance();
        const auto body = db->findCamera(meta->getMake(), meta->getModel(), true);
        if (!body) return;
        profile_params.lcMode = LensProfParams::LcMode::LENSFUNMANUAL;
        profile_params.lfCameraMake = body.getMake();
        profile_params.lfCameraModel = body.getModel();
        const auto camera_make = name_key(meta->getMake());
        auto lens = meta->getLens();
        auto candidates = db->profileCandidates(body, lens);
        auto names = lens_names.find(name_key(lens));
        // Some maker notes only say "Manual lens". Use the cached standard EXIF
        // name for reviewed aliases when the normal camera/mount search found nothing.
        if (candidates.empty() && names == lens_names.end()) {
            try {
                Exiv2Metadata metadata(meta->getFileName());
                metadata.load();
                const auto& exif = metadata.exifData();
                const auto tag = exif.findKey(Exiv2::ExifKey("Exif.Photo.LensModel"));
                if (tag != exif.end()) names = lens_names.find(name_key(tag->toString()));
            } catch (const std::exception&) {
                // Optional metadata cannot prevent development of the RAW.
            }
        }
        std::set<std::string> exact;
        const bool use_alias = candidates.empty();
        if (names != lens_names.end()) {
            for (const auto& entry : names->second) {
                if (!entry.camera.empty() && entry.camera != camera_make) continue;
                if (use_alias && entry.camera.empty()) continue;
                exact.insert(entry.profile);
                if (use_alias) {
                    for (const auto& result : db->profileCandidates(body, entry.model))
                        if (result.getLens().raw() == entry.profile) candidates.push_back(result);
                }
            }
        }
        for (const auto& candidate : candidates) {
            const std::string name = candidate.getLens().raw();
            if (name.size() >= sizeof(OpenRoomAdjustments::lens_model) || std::any_of(
                lens_profiles.begin(), lens_profiles.end(), [&](const Profile &p) { return p.name == name; })) continue;
            profile_params.lfLens = name;
            auto modifier = db->findModifier(profile_params, meta, source_width, source_height, params.coarse, -1);
            if (!modifier) continue;
            const unsigned flags = (modifier->hasDistortionCorrection() ? 1u : 0u) |
                (modifier->hasCACorrection() ? 2u : 0u) | (modifier->hasVignettingCorrection() ? 4u : 0u);
            if (flags) lens_profiles.push_back({name, flags});
        }
        if (lens_profiles.size() > 1) {
            Profile* match = nullptr;
            for (auto& profile : lens_profiles) {
                if (!exact.count(profile.name)) continue;
                if (match) return; // More than one calibrated model has this spelling.
                match = &profile;
            }
            if (match) match->flags |= exact_auto_match;
        }
    }

    Session(const char* path, const float* rgba, uint32_t width, uint32_t height, uint32_t bound, const Session* shared = nullptr)
        : decoded(shared ? shared->decoded : std::make_shared<Decoded>()), raw(!rgba), original_bound(bound) {
        int code = 0;
        if (!shared) {
            // Camera tone matching reads a separate embedded preview. Let that
            // decoder run alongside sensor unpacking.
            std::future<RawImageSource::CameraPreview> camera;
            if (raw && path && cache_wb) {
                camera = std::async(std::launch::async | std::launch::deferred, [path] {
#ifdef _WIN32
                    Utf8FileLocale locale;
#endif
                    return RawImageSource::readCameraPreview(path);
                });
            }
#ifdef _OPENMP
            PreviewThreads threads;
#endif
            decoded->image.reset(rgba ? static_cast<InitialImage*>(new LinearSource(rgba, width, height)) : InitialImage::load(path, true, &code));
            if (camera.valid() && decoded->image) {
                if (auto* sensor = dynamic_cast<RawImageSource*>(decoded->image->getImageSource())) {
                    try {
                        sensor->cameraPreview.reset(new RawImageSource::CameraPreview(camera.get()));
                    } catch (const std::exception&) {
                        // The normal histogram path can still read the preview.
                    }
                }
            }
        }
        initial = decoded->image.get();
        if (!initial || code) throw std::runtime_error("rtengine cannot decode the photo (" + std::to_string(code) + ")");
        auto_ca_supported = raw && initial->getImageSource()->getSensorType() == ST_BAYER;
        initial->getImageSource()->getFullSize(source_width, source_height);
        if (source_width <= 0 || source_height <= 0 || uint64_t(source_width) * source_height > 120000000) {
            throw std::runtime_error("Development input exceeds 120 megapixels or is empty");
        }
        camera_wb = initial->getImageSource()->getWB();
        camera = initial->getMetaData()->getCamera();
        if (shared) {
            lens_profiles = shared->lens_profiles;
            profile_params = shared->profile_params;
        } else {
            find_profiles();
        }
        params.raw.ca_avoidcolourshift = true;
        params.icm.workingProfile = "sRGB";
        params.icm.outputProfile = "No ICM: sRGB output";
        params.icm.inputProfile = raw ? "(cameraICC)" : "(none)";
        params.icm.toneCurve = false;
        params.icm.applyLookTable = false;
        params.icm.applyHueSatMap = true;
        params.icm.applyBaselineExposureOffset = true;
        params.toneCurve.autoexp = false;
        // Exposure is a linear gain after denoising; it needs no display-tone update.
        params.toneCurve.expcomp = 0.;
        // Reconstruct clipped sensor channels before the camera matrix amplifies their imbalance.
        params.toneCurve.hrenabled = raw;
        params.toneCurve.method = "Blend";
        params.toneCurve.clampOOG = false;
        params.wb.method = "Custom";
        params.wb.observer = ColorTemp::DEFAULT_OBSERVER;
    }

    // The worker serializes requests. Only a sensor correction changes the mosaic.
    // No GUI coordinator, display buffers, listeners, or asynchronous settings copy.
    void prepareSensor(ImageSource& source) {
        auto* sensor = dynamic_cast<RawImageSource*>(&source);
        const auto type = source.getSensorType();
        const bool fast = original_bound == 384;
        const bool eligible = sensor && (type == ST_BAYER || type == ST_FUJI_XTRANS)
            && sensor->getFrameCount() == 1 && !params.raw.ca_autocorrect;
        const bool prepared = eligible && !fast && decoded->draft_lens
            && *decoded->draft_lens == params.lensProf;
        decoded->draft_lens.reset();
        // A reopened session shares the decoded RAW and its mutable RGB planes.
        // Invalidate any earlier session before changing those planes.
        revision = ++decoded->revision;

        RAWParams rp = params.raw;
        if (fast) {
            rp.bayersensor.method = RAWParams::BayerSensor::getMethodString(RAWParams::BayerSensor::Method::FAST);
            rp.xtranssensor.method = RAWParams::XTransSensor::getMethodString(RAWParams::XTransSensor::Method::FAST);
            rp.bayersensor.ccSteps = rp.xtranssensor.ccSteps = 0;
        }
        if (!prepared) {
            source.setCurrentFrame(rp.bayersensor.imageNum);
            float r = 0.f, g = 0.f, b = 0.f;
            source.preprocess(rp, params.lensProf, params.coarse, r, g, b, false);
        }
        const bool bayer = type == ST_BAYER;
        if (bayer) source.setBorder(rp.bayersensor.border);
        else if (type == ST_FUJI_XTRANS) source.setBorder(rp.xtranssensor.border);
        sensor_tiles.done.clear();
        if (eligible && !fast && sensor->supportsPreviewRegion() && area.getWidth() && area.getSkip() == 1
                && sensor->demosaicPreview(rp, area, sensor_tiles)) return;
        const bool automatic = bayer ? rp.bayersensor.dualDemosaicAutoContrast : rp.xtranssensor.dualDemosaicAutoContrast;
        double contrast = bayer ? rp.bayersensor.dualDemosaicContrast : rp.xtranssensor.dualDemosaicContrast;
        source.demosaic(rp, automatic, contrast);
        // FAST leaves the single-frame mosaic intact for the final demosaic.
        if (eligible && fast) decoded->draft_lens.reset(new LensProfParams(params.lensProf));
        // A final Bayer or X-Trans projection reads the RGB planes only.
        // A change of sensor corrections rebuilds rawData from the immutable RAW.
        if (eligible && !fast) sensor->releasePreviewMosaic();
    }

    void project(ImageSource& source, bool preprocess) {
#ifdef _OPENMP
        PreviewThreads threads;
#endif
        if (preprocess) {
            prepareSensor(source);
        } else if (!sensor_tiles.done.empty() &&
                !static_cast<RawImageSource&>(source).demosaicPreview(params.raw, area, sensor_tiles)) {
            prepareSensor(source);
        }
        const auto& wb = params.wb;
        const ColorTemp balance = wb.enabled
            ? ColorTemp(wb.temperature, wb.green, wb.equal, wb.method, wb.observer) : ColorTemp();
        int w, h;
        source.getFullSize(w, h);
        const PreviewProps view = area.getWidth() ? area : PreviewProps(0, 0, w, h, area.getSkip());
        source.getSize(view, w, h);
        if (!projection || projection->getWidth() != w || projection->getHeight() != h) {
            projection.reset();
            projection.reset(new Imagefloat(w, h));
        }
        // The editor can keep the sums it just computed for Fit. Otherwise the
        // first WB adjustment must reread every sensor pixel. A one-shot import
        // and a separate FAST demosaic won't use that grid again.
        const bool keep_sums = !preprocess || (cache_wb && original_bound >= 1600);
        source.getImage(balance, TR_NONE, projection.get(), view, params.toneCurve, params.raw, keep_sums);
        if (!source.openroomInterrupted) source.convertColorSpace(projection.get(), params.icm, balance);
    }

    std::array<float, 12> detailKey(const OpenRoomAdjustments& a, float scale) const {
        return {{a.sharpen, a.sharpen ? a.sharpen_radius : 0.f, a.sharpen ? a.sharpen_detail : 0.f,
            a.sharpen ? a.sharpen_masking : 0.f, a.noise_luma, a.noise_color, scale,
            a.ca_red, a.ca_blue, float(a.defringe), a.defringe ? a.defringe_radius : 0.f,
            a.defringe ? a.defringe_threshold : 0.f}};
    }

    static SharpeningParams sharpening(const OpenRoomAdjustments& a, float scale) {
        SharpeningParams p;
        p.enabled = a.sharpen > 0;
        p.radius = std::max(0.3f, a.sharpen_radius * scale);
        p.amount = std::round(a.sharpen * (0.4f + a.sharpen_detail * 0.006f));
        p.contrast = a.sharpen_masking;
        return p;
    }

    void makeDraft(const Imagefloat* source, std::array<int, 4> rect, bool tile) {
        const int left_edge = rect[0], top_edge = rect[1], sw = rect[2], sh = rect[3];
        const int edge = std::max(sw, sh), step = (edge + 383) / 384;
        const int w = tile ? (sw + step - 1) / step : std::max(1, int((int64_t(sw) * 384 + edge / 2) / edge));
        const int h = tile ? (sh + step - 1) / step : std::max(1, int((int64_t(sh) * 384 + edge / 2) / edge));
        if (draft_source == source && draft && draft_rect == rect && draft->getWidth() == w && draft->getHeight() == h) return;
        draft_rect = rect;
        draft.reset(new Imagefloat(w, h));
#ifdef _OPENMP
#pragma omp parallel for schedule(static)
#endif
        for (int y = 0; y < h; ++y) {
            const int top = int(int64_t(y) * sh / h), bottom = int(int64_t(y + 1) * sh / h);
            for (int x = 0; x < w; ++x) {
                const int left = int(int64_t(x) * sw / w), right = int(int64_t(x + 1) * sw / w);
                float r = 0.f, g = 0.f, b = 0.f;
                for (int j = top; j < bottom; ++j) for (int i = left; i < right; ++i) {
                    r += source->r(top_edge + j, left_edge + i);
                    g += source->g(top_edge + j, left_edge + i);
                    b += source->b(top_edge + j, left_edge + i);
                }
                const float inv = 1.f / ((right - left) * (bottom - top));
                draft->r(y,x) = r * inv; draft->g(y,x) = g * inv; draft->b(y,x) = b * inv;
            }
        }
        draft_source = source;
    }

    static void copyArea(const Imagefloat& source, Imagefloat& dest, int x, int y) {
        if (x < 0 || y < 0 || x + dest.getWidth() > source.getWidth() || y + dest.getHeight() > source.getHeight())
            throw std::runtime_error("Invalid projected image area");
        for (int i = 0; i < dest.getHeight(); ++i) {
            std::copy_n(source.r(y + i) + x, dest.getWidth(), dest.r(i));
            std::copy_n(source.g(y + i) + x, dest.getWidth(), dest.g(i));
            std::copy_n(source.b(y + i) + x, dest.getWidth(), dest.b(i));
        }
    }

    void render(const OpenRoomAdjustments& a, OpenRoomFrame& out, uint32_t bound, const uint32_t* region,
                int retry = 0, bool refining = false) {
        const auto checkpoint = [refining] {
            if (refining && overviewInterrupted()) throw std::runtime_error("Overview interrupted");
        };
        checkpoint();
        const bool repeated_render = output != nullptr;
        const bool draft_region = region && bound == 384;
        if (bound > 4096 || (region && ((bound && !draft_region) || !region[2] || !region[3] ||
            uint64_t(region[0]) + region[2] > uint32_t(source_width) ||
            uint64_t(region[1]) + region[3] > uint32_t(source_height))))
            throw std::runtime_error("Invalid rtengine preview area");
#ifdef _OPENMP
        // Settled display edits can parallelize spatial filters without competing with another draft.
        const bool settled = !first && bound >= 1600;
        const int threads = std::min(omp_get_num_procs(), !bound || bound >= uint32_t(std::max(source_width, source_height)) || settled ? 8 : 4);
        omp_set_num_threads(threads);
#endif
        const Profile* selected = nullptr;
        LensProfParams correction;
        unsigned lens_flags = 0;
        if (a.lens_profile) {
            for (const auto& profile : lens_profiles) {
                if (a.lens_model[0] ? profile.name == a.lens_model : (lens_profiles.size() == 1 || (profile.flags & exact_auto_match))) {
                    selected = &profile;
                    correction = profile_params;
                    correction.lfLens = profile.name;
                    lens_flags = profile.flags;
                    correction.useDist = lens_flags & 1;
                    correction.useCA = lens_flags & 2;
                    correction.useVign = lens_flags & 4;
                    break;
                }
            }
        }
        const bool auto_ca = auto_ca_supported && a.ca_auto && !(lens_flags & 2);
        const auto& sensor_profile = (lens_flags & 4) ? correction : no_profile;
        const bool preprocess = first || revision != decoded->revision ||
            auto_ca != params.raw.ca_autocorrect || sensor_profile != params.lensProf;
        const double base_temp = a.raw_temperature > 0 ? a.raw_temperature : camera_wb.getTemp();
        const double temp = base_temp > 0 ? base_temp : 6504.;
        const int temperature = std::round(std::max(1500., std::min(60000., temp * std::pow(2., a.raw_temperature > 0 ? 0. : a.temperature / 200.))));
        double green = a.raw_temperature > 0 ? std::pow(2., -a.raw_tint / 150.)
            : camera_wb.getGreen() * std::pow(2., -a.tint / 150.);
        green = std::max(0.02, std::min(100., green));
        const bool wb_enabled = raw || a.temperature != 0 || a.tint != 0;
        const bool same_params = !preprocess && params.wb.temperature == temperature &&
            params.wb.green == green && params.wb.enabled == wb_enabled;
        if (preprocess) {
            params.raw.ca_autocorrect = auto_ca;
            params.lensProf = sensor_profile;
        }
        if (first && raw) {
            // Fit once to the embedded camera JPEG; slider updates reuse the same curve.
            try {
                std::vector<double> points;
                initial->getImageSource()->getAutoMatchedToneCurve(params.icm, params.raw, params.wb.observer, points);
                if (points.size() > 1) {
                    DiagonalCurve curve(points);
                    camera_curve.Set(curve, Color::sRGBGammaCurve);
                    float previous_value = 0.f;
                    for (int i = 0; i < 65536; ++i) {
                        const float value = camera_curve.lutToneCurve[i];
                        if (!std::isfinite(value)) {
                            camera_curve.Reset();
                            break;
                        }
                        // Spline overshoot and float rounding must not reverse highlight levels.
                        previous_value = std::max(previous_value, std::min(value, 65535.f));
                        camera_curve.lutToneCurve[i] = previous_value;
                    }
                }
            } catch (const std::exception&) {
                // A damaged or missing JPEG must not prevent sensor-data development.
                camera_curve.Reset();
            }
            DCPProfileApplyState state;
            if (auto* profile = initial->getImageSource()->getDCP(params.icm, state)) {
                // The early linear hook skips DCP step 2; fold its exposure-only gain into output.
                float red = 1.f, green = 1.f, blue = 1.f;
                profile->step2ApplyTile(&red, &green, &blue, 1, 1, 1, state);
                profile_gain = red;
            }
        }
        const bool lens_geometry = lens_flags & 3;
        const bool geometry = lens_geometry || a.ca_red != 0 || a.ca_blue != 0;
        const bool noise = a.noise_luma > 0 || a.noise_color > 0;
        const bool needs_detail = geometry || a.sharpen > 0 || noise || a.defringe;
        const auto configure_lens = [&](ProcParams& detail) {
            detail.lensProf = correction;
            detail.icm.workingProfile = "sRGB";
            detail.cacorrection.red = a.ca_red * 0.00005;
            detail.cacorrection.blue = a.ca_blue * 0.00005;
        };
        const bool geometry_only = geometry && !a.defringe && !a.sharpen && !noise;
        const auto* sensor = dynamic_cast<const RawImageSource*>(initial->getImageSource());
        const int source_edge = std::max(source_width, source_height);
        int skip = bound ? std::max(1, source_edge / int(bound)) : 1;
        if (draft_region) {
            skip = int((std::max(region[2], region[3]) + bound - 1) / bound);
            // Some sensors and spatial corrections need the surrounding projection.
            // A tight zoom must never turn a drag into a full-resolution denoise.
            if (needs_detail || !sensor || !sensor->supportsPreviewRegion())
                skip = std::max(skip, (source_edge + 1599) / 1600);
        }
        const std::array<float, 7> noise_key{{a.noise_luma, a.noise_color, a.ca_red, a.ca_blue,
            float(a.defringe), a.defringe ? a.defringe_radius : 0.f, a.defringe ? a.defringe_threshold : 0.f}};
        // The drag and display have different scales. At zero amount a zoomed
        // view can still use the pre-sharpen overview and later resume from Lab.
        const bool restore_noise = !a.sharpen && display_sharp && display_sharp->noise_overview &&
            (region || bound == 384);
        if (display_sharp && output == display_sharp->noise_overview.get()) output = nullptr;
        if (!same_params || detail_profile != selected || noise_key != denoise_key || (!a.sharpen && !restore_noise)) {
            display_sharp.reset();
            drag_sharp.reset();
        }
        // The complete unsharpened image is already the input to sharpening.
        // Move it before a reduced drag replaces the projection. Never promote a tile.
        if (raw && a.sharpen > 0 && (noise || a.defringe) && !display_sharp && detailed &&
            !area.getWidth() && linear && same_params && detail_profile == selected &&
            detail_rect == std::array<int, 4>{0, 0, linear->getWidth(), linear->getHeight()}) {
            auto input = a;
            input.sharpen = 0.f;
            if (detail_key == detailKey(input, float(std::max(detail_rect[2], detail_rect[3])) / source_edge)) {
                const int scale = area.getSkip();
                const bool whole = scale == 1 && noise && !a.defringe && sensor && sensor->supportsPreviewRegion() &&
                    draft_source == detailed.get() && draft_rect == detail_rect;
                // A draft of a tile may have rounded the short edge differently.
                // makeDraft is a no-op for an existing whole-photo draft.
                if (whole) makeDraft(detailed.get(), detail_rect, false);
                denoised.reset();
                display_sharp.reset(new PreviewSharpen(std::move(detailed), scale));
                if (whole) display_sharp->noise_overview = std::move(draft);
                denoise_key = noise_key;
                draft_source = output = nullptr;
            }
        }
        auto& sharp = draft_region ? drag_sharp : display_sharp;
        std::array<uint32_t, 4> reduced{};
        if (draft_region) {
            reduced = {region[0] / skip, region[1] / skip,
                       (region[2] + skip - 1) / skip, (region[3] + skip - 1) / skip};
        }
        const auto* sharp_region = draft_region ? reduced.data() : region;
        const bool sharp_request = raw && a.sharpen > 0 &&
            ((bound == 0 && region && uint64_t(region[2]) * region[3] <= 32000000) ||
             draft_region || (bound >= 1600 && repeated_render));
        if (sharp && (draft_region || (!restore_noise && bound != 384)) && (!sharp_request || skip != sharp->skip ||
            !PreviewSharpen::supports(sharp->width, sharp->height, sharp_region))) sharp.reset();
        const bool reuse_sharp = sharp_request && sharp;
        // A gain or downstream color change can use the display's existing projection. Keep
        // the larger buffers in place so the settled frame can reuse them after the drag.
        // After releasing a zoom slider the UI requests a whole-photo histogram. Preserve
        // a small pre-exposure overview across that request instead of evicting the tile.
        if ((overview || pending_overview) && (!same_params || selected != overview_profile || detailKey(a, 1.f) != overview_key)) {
            if (output == overview.get()) output = nullptr;
            overview.reset();
            pending_overview.reset();
        }
        // The corrected Fit projection precedes sharpening, defringe and noise reduction.
        // These edits can share the zoom-return slot without retaining another image.
        const std::array<float, 2> ca{{a.ca_red, a.ca_blue}};
        if (fit_projection && (!same_params || selected != detail_profile || ca != fit_ca)) {
            if (output == fit_projection.get()) output = nullptr;
            fit_projection.reset();
        }
        const auto keep_fit = [&](std::unique_ptr<Imagefloat> image) {
            fit_skip = area.getSkip();
            fit_ca = ca;
            fit_projection = std::move(image);
        };
        const auto use_projection = [&](const Imagefloat* image, std::array<int, 4> rect = {}) {
            output = image;
            copy_rect = rect[2] ? rect : std::array<int, 4>{0, 0, output->getWidth(), output->getHeight()};
            if (copy_rect[0] < 0 || copy_rect[1] < 0 || copy_rect[0] + copy_rect[2] > output->getWidth() ||
                copy_rect[1] + copy_rect[3] > output->getHeight())
                throw std::runtime_error("Unexpected rtengine preview dimensions");
            gain = std::pow(2.f, a.exposure) * profile_gain / 65535.f;
            out = {uint32_t(copy_rect[2]), uint32_t(copy_rect[3]), uint32_t(source_width), uint32_t(source_height), camera_wb.getTemp(), camera_wb.getGreen()};
        };
        const bool can_project = region && sensor && sensor->supportsPreviewRegion();
        const bool local_noise = can_project && noise && !a.sharpen && !a.defringe &&
            source_width >= 32 && source_height >= 32;
        std::array<int, 4> requested{};
        if (region) requested = {int(region[0]), int(region[1]), int(region[2]), int(region[3])};
        // Exposure and the camera curve are applied at copy time. Keep the
        // pre-gain viewport while projecting narrow borders for a pan.
        const bool same_zoom = same_params && selected == detail_profile && (geometry_only || !needs_detail);
        const bool border = can_project && !bound && same_zoom && uint64_t(region[2]) * region[3] <= 2 * 1024 * 1024;
        const auto release_zoom = [&] {
            if (output == zoom_projection.get()) output = nullptr;
            if (draft_source == zoom_projection.get()) draft_source = nullptr;
            zoom_projection.reset();
        };
        if (zoom_projection && (!same_zoom || ca != zoom_ca || (!region && bound != 384))) release_zoom();
        if (can_project && same_zoom) {
            const auto reuse = [&](const Imagefloat* pixels, const std::array<int, 4>& rect) {
                const int x = requested[0] - rect[0], y = requested[1] - rect[1];
                if (x < 0 || y < 0 || x + requested[2] > rect[2] || y + requested[3] > rect[3]) return false;
                const std::array<int,4> slice{x, y, requested[2], requested[3]};
                if (draft_region) {
                    makeDraft(pixels, slice, true);
                    use_projection(draft.get());
                } else use_projection(pixels, slice);
                return true;
            };
            if (zoom_projection && reuse(zoom_projection.get(), zoom_rect)) return;
            if (zoom_projection && !bound && !border) release_zoom();
            if (!zoom_projection && !bound && linear && area.getWidth() && area.getSkip() == 1) {
                auto& pixels = geometry ? detailed : projection;
                const auto rect = geometry ? detail_rect : std::array<int,4>{area.getX(),area.getY(),area.getWidth(),area.getHeight()};
                const float scale = float(std::max(linear->getWidth(), linear->getHeight())) / source_edge;
                if (pixels && pixels->getWidth() == rect[2] && pixels->getHeight() == rect[3] &&
                    (!geometry || detail_key == detailKey(a, scale))) {
                    if (reuse(pixels.get(), rect)) return;
                    if (border && uint64_t(rect[2]) * rect[3] <= 8 * 1024 * 1024 &&
                        ((requested[2] <= rect[2]/2 && requested[3] >= rect[3]) ||
                         (requested[3] <= rect[3]/2 && requested[2] >= rect[2]))) {
                        zoom_rect = rect;
                        zoom_ca = ca;
                        zoom_projection = std::move(pixels);
                        if (!geometry) linear = nullptr;
                        draft_source = nullptr;
                    }
                }
            }
        }
        if (local_noise && !first && same_params && area.getSkip() == 1 &&
            detailed && detail_profile == selected && detail_key == detailKey(a, 1.f)) {
            // A small pan often exposes only a strip of the tiles already processed.
            const int x = requested[0] - detail_rect[0], y = requested[1] - detail_rect[1];
            if (x >= 0 && y >= 0 && x + requested[2] <= detail_rect[2] && y + requested[3] <= detail_rect[3]) {
                const std::array<int, 4> slice{x, y, requested[2], requested[3]};
                if (draft_region) {
                    makeDraft(detailed.get(), slice, true);
                    use_projection(draft.get());
                } else use_projection(detailed.get(), slice);
                return;
            }
            if (draft_region) {
                // Moving to a different tile with unchanged sensor settings used to
                // downsample the original. Keep its resolution even after eviction.
                render(a, out, 0, region);
                makeDraft(output, copy_rect, true);
                use_projection(draft.get());
                return;
            }
        }
        // An exposure change after zooming out needs the pre-gain projection,
        // even when Rust still holds the previous gain's display pixels.
        if (!region && bound >= 1600 && geometry_only && fit_projection && fit_skip == skip) {
            use_projection(fit_projection.get());
            return;
        }
        // A settled noise edit previously had the full-size filtered photo here.
        // Recreate it only on demand, after the visible tile has been delivered.
        // Averaging a reduced denoise changes the 0/255 clipping indicators.
        if (!region && bound == 384 && original_bound != 384 && noise && !a.sharpen && !a.defringe &&
            !first && same_params && area.getSkip() == 1 && detailed &&
            detail_profile == selected && detail_key == detailKey(a, 1.f) &&
            (detail_rect[2] != source_width || detail_rect[3] != source_height)) {
            if (display_sharp && display_sharp->noise_overview) {
                use_projection(display_sharp->noise_overview.get());
                return;
            }
            auto visible = std::move(detailed);
            try {
                render(a, out, 0, nullptr, 0, std::getenv("OPENROOM_OVERVIEW_INTERRUPT") != nullptr);
            } catch (...) {
                // Keep the finished tile available to the next gesture and to
                // a later retry. A partially accumulated image is never cached.
                detailed = std::move(visible);
                output = detailed.get();
                throw;
            }
            makeDraft(detailed.get(), {0, 0, source_width, source_height}, false);
            use_projection(draft.get());
            return;
        }
        const bool entering_zoom = region && !area.getWidth() && !overview && !pending_overview && area.getSkip() > 1;
        if ((bound == 384 || entering_zoom) && original_bound != 384 && !first && same_params && linear) {
            const auto size = std::max(linear->getWidth(), linear->getHeight());
            const bool detail_ready = detailed && detail_profile == selected &&
                detail_key == detailKey(a, float(size) / std::max(source_width, source_height));
            // The histogram after a drag is downsampled from this same projection.
            // Fill in the unrequested pixels only when an overview is actually used.
            if (detail_ready && drag_sharp && (!region || entering_zoom) && !area.getWidth() &&
                drag_sharp->skip == area.getSkip() && size > 384 &&
                (detailed->getWidth() != linear->getWidth() || detailed->getHeight() != linear->getHeight())) {
                auto& detail_params = detailParams();
                detail_params.sharpening = sharpening(a, float(size) / source_edge);
                ImProcFunctions functions(&detail_params, true);
                functions.setScale(1.);
                const std::array<int, 4> all{0, 0, drag_sharp->width, drag_sharp->height};
                auto result = drag_sharp->render(functions, detail_params.sharpening, all);
                draft_source = nullptr;
                detailed = std::move(result);
                detail_rect = all;
            }
            const auto* source = needs_detail ? (detail_ready ? detailed.get() : nullptr) : linear;
            const bool entire = source && !area.getWidth() && size > 384 &&
                source->getWidth() == linear->getWidth() && source->getHeight() == linear->getHeight();
            // During a WB drag on a zoomed photo only the visible part of the
            // reduced projection has been corrected. Preserve the small linear
            // input across release. Most drafts never need a whole-photo histogram.
            const bool partial_lens = geometry_only && detail_ready && !entire && !area.getWidth() &&
                area.getSkip() > 1 && size > 384 && size <= 1600;
            if (entering_zoom && (entire || partial_lens) && size <= 6144) {
                overview_profile = selected;
                overview_key = detailKey(a, 1.f);
                if (partial_lens) {
                    pending_overview.reset(new Imagefloat(linear->getWidth(), linear->getHeight()));
                    linear->copyData(pending_overview.get());
                } else {
                    makeDraft(source, {0, 0, source->getWidth(), source->getHeight()}, false);
                    overview = std::move(draft);
                    draft_source = nullptr;
                }
                // Move, never copy. Retain at most 48 MiB alongside the overview.
                if (entire && raw && geometry_only && detail_ready &&
                    size_t(source->getWidth()) * source->getHeight() <= 4 * 1024 * 1024) {
                    keep_fit(std::move(detailed));
                }
            }
            if (!region && (partial_lens || (pending_overview && area.getWidth()))) {
                const auto* input = partial_lens ? linear : pending_overview.get();
                const int w = input->getWidth(), h = input->getHeight();
                Imagefloat corrected(w, h);
                auto& detail = detailParams();
                configure_lens(detail);
                ImProcFunctions functions(&detail, true);
                functions.setScale(1.);
                functions.transform(const_cast<Imagefloat*>(input), &corrected, 0, 0, 0, 0, w, h, w, h,
                    initial->getMetaData(), initial->getImageSource()->getRotateDegree(), true);
                makeDraft(&corrected, {0, 0, w, h}, false);
                draft_source = nullptr;
                if (!partial_lens) {
                    overview = std::move(draft);
                    pending_overview.reset();
                }
                use_projection(partial_lens ? draft.get() : overview.get());
                return;
            }
            // A corrected native tile may include a halo for clarity or texture. Average only
            // the requested sensor pixels and keep the full-quality projection for release.
            const int x = needs_detail ? detail_rect[0] : area.getX();
            const int y = needs_detail ? detail_rect[1] : area.getY();
            const bool covers = draft_region && source && area.getSkip() == 1 &&
                int(region[0]) >= x && int(region[1]) >= y && int(region[0] + region[2]) <= x + source->getWidth()
                && int(region[1] + region[3]) <= y + source->getHeight();
            const bool use_overview = !region && area.getWidth() && overview;
            if (covers || (!region && entire)) {
                makeDraft(source, region
                    ? std::array<int, 4>{int(region[0]) - x, int(region[1]) - y, int(region[2]), int(region[3])}
                    : std::array<int, 4>{0, 0, source->getWidth(), source->getHeight()}, draft_region);
            }
            if (covers || (!region && entire) || use_overview) {
                use_projection(use_overview ? overview.get() : draft.get());
                return;
            }
        }
        const bool full_ready = linear && same_params && area.getSkip() == 1 && !area.getWidth();
        // Wavelet denoise has independent overlapping tiles. Keep the original grid
        // and include each contributor in full, even at an edge of the viewport.
        const bool tiled_noise = local_noise && !draft_region;
        ImProcFunctions::DenoiseWindow window{};
        auto input = requested;
        if (tiled_noise) {
            window = ImProcFunctions::denoiseWindow(source_width, source_height, requested[0], requested[1], requested[2], requested[3]);
            input = {window.x, window.y, window.width, window.height};
        }
        // A small image or a viewport spanning all tiles is a full projection.
        // Keep that distinction for the whole-photo histogram after zooming.
        const bool all_tiles = tiled_noise && input[2] == source_width && input[3] == source_height;
        if (all_tiles) display_sharp.reset(); // The new full RGB image replaces its Lab counterpart.
        const bool project_region = can_project && !all_tiles && (!full_ready || draft_region || tiled_noise) &&
            (!needs_detail || (!draft_region && (geometry_only || tiled_noise) && retry < 2));
        int x = 0, y = 0, w = 0, h = 0;
        if (project_region) {
            auto footprint = input;
            const bool estimate = geometry && !retry && !lens_margin[0] && !lens_margin[1];
            if (estimate) {
                // A narrow pan strip may be much smaller than the displacement
                // at the edge of a wide-angle lens. Project its border first.
                auto& detail = detailParams();
                configure_lens(detail);
                ImProcFunctions functions(&detail, true);
                functions.setScale(1.);
                const auto modifier = lens_geometry ? LFDatabase::getInstance()->findModifier(
                    correction, initial->getMetaData(), source_width, source_height,
                    detail.coarse, initial->getImageSource()->getRotateDegree()) : nullptr;
                functions.transCoord(source_width, source_height, input[0], input[1], input[2], input[3],
                    footprint[0], footprint[1], footprint[2], footprint[3], -1, modifier.get());
            }
            // Keep the cubic footprint and a small TCA margin. Transform checks
            // every actual sample and retries with the measured displacement.
            const int pad_x = estimate ? 8 : geometry ? std::max(4 + source_width / 64, lens_margin[0]) : 0;
            const int pad_y = estimate ? 8 : geometry ? std::max(4 + source_height / 64, lens_margin[1]) : 0;
            x = std::max(0, footprint[0] - pad_x);
            y = std::max(0, footprint[1] - pad_y);
            w = std::min(source_width, footprint[0] + footprint[2] + pad_x) - x;
            h = std::min(source_height, footprint[1] + footprint[3] + pad_y) - y;
        }
        const bool view_changed = !reuse_sharp && ((!first && !linear) || area.getSkip() != skip || x != area.getX() || y != area.getY() ||
            w != area.getWidth() || h != area.getHeight());
        if (view_changed) {
            area.set(x, y, w, h, skip);
            linear = output = nullptr;
        }
        std::unique_ptr<Imagefloat> result;
        if (view_changed || !same_params) {
            draft_source = nullptr;
            // A failed projection must not expose partially updated pixels or
            // cause a retry of a failed sensor correction to skip preprocessing.
            linear = output = nullptr;
            first = preprocess;
            auto* source = initial->getImageSource();
            source->openroomCancelled = refining ? overviewInterrupted : nullptr;
            source->openroomInterrupted = false;
            params.wb.enabled = wb_enabled;
            params.wb.temperature = temperature;
            params.wb.green = green;
            project(*source, preprocess);
            if (source->openroomInterrupted) {
                throw std::runtime_error("Overview interrupted");
            }
            linear = projection.get();
            first = false;
            // A settled WB edit overwrites the entire lens-corrected Fit image.
            // Reuse its storage, never its contents or the previous draft.
            if (!view_changed && !region && bound >= 1600 && geometry_only && detailed &&
                detailed->getWidth() == linear->getWidth() && detailed->getHeight() == linear->getHeight()) {
                result = std::move(detailed);
            } else {
                detailed.reset();
            }
            denoised.reset();
        }
        if (!linear) throw std::runtime_error("rtengine returned no floating-point image");
        checkpoint();
        // RAW stages can be larger than the final preview because their skip is integral.
        const int stage_width = reuse_sharp ? sharp->width : linear->getWidth();
        const int stage_height = reuse_sharp ? sharp->height : linear->getHeight();
        const float detail_scale = tiled_noise ? 1.f : (raw ? float(std::max(stage_width, stage_height)) / source_edge : a.scale);
        const auto key = detailKey(a, detail_scale);
        if (detail_profile != selected) {
            detailed.reset();
            denoised.reset();
            detail_profile = selected;
        }
        std::array<int, 4> detail_area{0, 0, stage_width, stage_height};
        if (draft_region && geometry_only && skip > 1 && sensor && sensor->supportsPreviewRegion() &&
            std::max(stage_width, stage_height) > 384 && std::max(stage_width, stage_height) <= 1600 &&
            reduced[0] + reduced[2] <= uint32_t(stage_width) && reduced[1] + reduced[3] <= uint32_t(stage_height)) {
            detail_area = {int(reduced[0]), int(reduced[1]), int(reduced[2]), int(reduced[3])};
        } else if (tiled_noise || (region && !draft_region && geometry_only &&
                   (project_region || !(detailed && key == detail_key && detail_rect == detail_area)))) {
            detail_area = input;
        }
        const bool preview_sharp = sharp_request && PreviewSharpen::supports(stage_width, stage_height, sharp_region);
        auto result_area = preview_sharp ? PreviewSharpen::aligned(sharp_region, stage_width, stage_height) : detail_area;
        // Keep already computed pan margins only if the resulting buffer fits in 96 MiB.
        if (tiled_noise) result_area = size_t(window.valid[2]) * window.valid[3] <= 8 * 1024 * 1024 ? window.valid : requested;
        if (needs_detail && (!detailed || key != detail_key || detail_rect != result_area)) {
            const bool cache_fit = raw && !region && !reuse_sharp && bound >= 1600 && !geometry_only &&
                geometry && size_t(stage_width) * stage_height <= 4 * 1024 * 1024;
            if (cache_fit && detailed && detail_rect == detail_area) {
                auto projection = a;
                projection.sharpen = projection.noise_luma = projection.noise_color = 0.f;
                projection.defringe = false;
                if (detail_key == detailKey(projection, detail_scale)) keep_fit(std::move(detailed));
            }
            draft_source = nullptr;
            detailed.reset();
            output = nullptr;
            auto& detail_params = detailParams();
            configure_lens(detail_params);
            detail_params.defringe.enabled = a.defringe;
            detail_params.defringe.radius = std::max(0.5f, a.defringe_radius * detail_scale);
            detail_params.defringe.threshold = std::round(a.defringe_threshold);
            // Detect chromatic outliers of any hue, including purple and green fringes.
            detail_params.defringe.huecurve.clear();
            detail_params.sharpening = sharpening(a, detail_scale);
            detail_params.dirpyrDenoise.enabled = noise;
            detail_params.dirpyrDenoise.luma = a.noise_luma;
            detail_params.dirpyrDenoise.chroma = a.noise_color;
            detail_params.dirpyrDenoise.Cmethod = "MAN";
            detail_params.dirpyrDenoise.C2method = "MANU";
            detail_params.dirpyrDenoise.autoGain = false;
            ImProcFunctions functions(&detail_params, true);
            if (refining) functions.openroomCancelled = overviewInterrupted;
            functions.setScale(1.);
            const bool needs_denoise = detail_params.dirpyrDenoise.enabled && detail_area[2] >= 32 && detail_area[3] >= 32;
            if (!needs_denoise || tiled_noise || noise_key != denoise_key) denoised.reset();
            if (!reuse_sharp && !result) result.reset(new Imagefloat(detail_area[2], detail_area[3]));
            if (!reuse_sharp && denoised) denoised->copyData(result.get());
            else if (!reuse_sharp) {
                if (cache_fit && fit_projection && fit_skip == skip &&
                    fit_projection->getWidth() == stage_width && fit_projection->getHeight() == stage_height) {
                    fit_projection->copyData(result.get());
                } else if (geometry) {
                    // Relative channel scaling works for Bayer, X-Trans and raster images alike.
                    int missing[2]{};
                    if (project_region) functions.openroomMissingSource = missing;
                    const int fw = project_region ? source_width : linear->getWidth(), fh = project_region ? source_height : linear->getHeight();
                    // A WB edit changes the samples, but the lens still maps the same pixels.
                    // A repeated draft can reuse up to 6 MiB without evicting the display map.
                    const bool small_draft = bound == 384 && !region && size_t(fw) * fh <= 256 * 1024;
                    if (lens_geometry && raw && (small_draft || (region && !bound) || bound >= 1600)) {
                        auto& map = small_draft ? draft_map : display_map;
                        const std::array<int, 6> view{fw, fh, detail_area[0], detail_area[1], detail_area[2], detail_area[3]};
                        const bool same_map = map.profile == selected && map.area == view && map.ca == ca;
                        // A one-off pan strip must not evict the center's white-balance map.
                        if (!same_map && !(border && zoom_projection)) {
                            map.coords.xy.reset();
                            map.profile = selected;
                            map.area = view;
                            map.ca = ca;
                        }
                        // Fit already calculates all of these coordinates on entry.
                        // Tiles and one-shot imports only keep a map after a repeat.
                        if (same_map || (cache_wb && !region && bound >= 1600)) {
                            functions.openroomMap = &map.coords;
                        }
                    }
                    functions.transform(const_cast<Imagefloat*>(linear), result.get(), detail_area[0], detail_area[1], x, y,
                        fw, fh, fw, fh,
                        initial->getMetaData(), initial->getImageSource()->getRotateDegree(), true);
                    checkpoint();
                    if (missing[0] || missing[1]) {
                        lens_margin[0] = std::max(lens_margin[0], missing[0]);
                        lens_margin[1] = std::max(lens_margin[1], missing[1]);
                        result.reset();
                        render(a, out, bound, region, retry + 1);
                        return;
                    }
                    if (cache_fit && repeated_render) {
                        std::unique_ptr<Imagefloat> base(new Imagefloat(stage_width, stage_height));
                        result->copyData(base.get());
                        keep_fit(std::move(base));
                    }
                } else if (tiled_noise) {
                    copyArea(*linear, *result, window.x - x, window.y - y);
                } else linear->copyData(result.get());
                if (a.defringe) {
                    LabImage lab(result->getWidth(), result->getHeight());
                    functions.rgb2lab(*result, lab, "sRGB");
                    functions.defringe(&lab);
                    functions.lab2rgb(lab, *result, "sRGB");
                }
            }
            if (needs_denoise && !denoised && !reuse_sharp) {
                checkpoint();
                NoiseCurve luma, chroma;
                // OpenRoom exposes manual strengths, so no curve-analysis image is needed.
                luma.Reset();
                chroma.Reset();
                float residual = 0, high_residual = 0;
                functions.RGB_denoise(2, result.get(), result.get(), nullptr, nullptr, nullptr, nullptr,
                    false, detail_params.dirpyrDenoise, 0., luma, chroma, residual, high_residual, tiled_noise ? &window : nullptr);
                checkpoint();
                if (tiled_noise && detail_area != result_area) {
                    // Discard incomplete overlap margins before caching the result.
                    std::unique_ptr<Imagefloat> tile(new Imagefloat(result_area[2], result_area[3]));
                    copyArea(*result, *tile, result_area[0] - window.x, result_area[1] - window.y);
                    result = std::move(tile);
                }
                // A zoomed edit alternates between a sharpened tile and a whole-photo
                // histogram. Reuse the existing denoise slot for the small overview
                // even while the tile owns Lab. Never retain another large projection.
                const auto pixels = size_t(result->getWidth()) * result->getHeight();
                const bool fits = display_sharp || drag_sharp
                    ? !region && bound == 384 && pixels <= 768 * 768
                    : pixels <= 32000000;
                if (fits && !preview_sharp && repeated_render && detail_params.sharpening.enabled) {
                    denoised.reset(new Imagefloat(result->getWidth(), result->getHeight()));
                    result->copyData(denoised.get());
                    denoise_key = noise_key;
                }
            }
            if (preview_sharp) {
                if (!sharp) {
                    denoised.reset();
                    sharp.reset(new PreviewSharpen(std::move(result), skip));
                    denoise_key = noise_key;
                }
                result = sharp->render(functions, detail_params.sharpening, result_area);
            } else if (detail_params.sharpening.enabled) {
                LabImage lab(result->getWidth(), result->getHeight());
                functions.rgb2lab(*result, lab, "sRGB");
                functions.sharpening(&lab, detail_params.sharpening);
                functions.lab2rgb(lab, *result, "sRGB");
            }
            detailed = std::move(result);
            detail_key = key;
            detail_rect = result_area;
        }
        if (!needs_detail && detailed) { draft_source = nullptr; detailed.reset(); denoised.reset(); }
        const int left = needs_detail ? result_area[0] : x;
        const int top = needs_detail ? result_area[1] : y;
        if (draft_region) {
            requested = {project_region ? 0 : int(reduced[0]) - left,
                         project_region ? 0 : int(reduced[1]) - top, int(reduced[2]), int(reduced[3])};
        } else if (region) {
            requested[0] -= left;
            requested[1] -= top;
        }
        use_projection(needs_detail ? detailed.get() : linear, requested);
    }

#if defined(__clang__) || (defined(__GNUC__) && __GNUC__ >= 9)
    // Four adjacent sensor pixels share a curve and a gain. Ties, out-of-gamut
    // samples and the last LUT interval retain the scalar Adobe mapping below.
    bool map_four(float* dest, const float* red, const float* green, const float* blue) const {
        using Quad = float __attribute__((vector_size(16)));
        using Index = int __attribute__((vector_size(16)));
        const auto read = [&](const float* channel) {
            Quad values;
            std::memcpy(&values, channel, sizeof(values));
            return values * gain * 65535.f;
        };
        const Quad r = read(red), g = read(green), b = read(blue);
        const Quad lower = r < g ? r : g, upper = r > g ? r : g;
        const Quad low = lower < b ? lower : b, high = upper > b ? upper : b;
        const Quad mid = lower > b ? lower : (upper < b ? upper : b);
        const Index valid = (low >= 0.f) & (high <= 65534.f) & (low < mid) & (mid < high);
        if (!(valid[0] & valid[1] & valid[2] & valid[3])) return false;
        const auto sample = [&](Quad value) {
            const auto* lut = &camera_curve.lutToneCurve[0];
            const Index idx = __builtin_convertvector(value, Index);
            Quad a, b;
            for (int i = 0; i < 4; ++i) {
                a[i] = lut[idx[i]];
                b[i] = lut[idx[i]+1];
            }
            return a + (b - a) * (value - __builtin_convertvector(idx, Quad));
        };
        const Quad lo = sample(low), hi = sample(high);
        const Quad m = lo + (hi - lo) * (mid - low) / (high - low);
        const auto channel = [&](Quad v) { return (v == low ? lo : (v == high ? hi : m)) / 65535.f; };
        const Quad rr = channel(r), gg = channel(g), bb = channel(b);
        for (int i = 0; i < 4; ++i) {
            dest[4*i] = rr[i];
            dest[4*i+1] = gg[i];
            dest[4*i+2] = bb[i];
            dest[4*i+3] = 1.f;
        }
        return true;
    }
#endif

    PreviewResize fit_resize, draft_resize;
    void copy_row(int y, float* pixels) const {
        const int width = copy_rect[2];
        for (int x = 0; x < width; ++x) {
            float* p = pixels + x * 4;
#if defined(__clang__) || (defined(__GNUC__) && __GNUC__ >= 9)
            if (camera_curve && (x & 3) == 0 && x + 4 <= width) {
                const int a = y + copy_rect[1], b = x + copy_rect[0];
                if (map_four(p, &output->r(a, b), &output->g(a, b), &output->b(a, b))) {
                    x += 3;
                    continue;
                }
            }
#endif
            float r = output->r(y + copy_rect[1], x + copy_rect[0]) * gain;
            float g = output->g(y + copy_rect[1], x + copy_rect[0]) * gain;
            float b = output->b(y + copy_rect[1], x + copy_rect[0]) * gain;
            if (camera_curve) {
                r *= 65535.f;
                g *= 65535.f;
                b *= 65535.f;
                const float low = std::min({r, g, b}), high = std::max({r, g, b});
                if (low >= 0.f && high <= 65535.f) {
                    // Keep AdobeToneCurve's channel tie-breaking and interpolation order.
                    if (r == g || g == b || r == b) {
                        camera_curve.Apply(r, g, b);
                    } else {
                        const auto& lut = camera_curve.lutToneCurve;
                        const float mid = std::max(std::min(r, g), std::min(std::max(r, g), b));
                        const float lo = lut[low], hi = lut[high];
                        const float m = lo + (hi - lo) * (mid - low) / (high - low);
                        r = r == low ? lo : r == high ? hi : m;
                        g = g == low ? lo : g == high ? hi : m;
                        b = b == low ? lo : b == high ? hi : m;
                    }
                } else {
                    // Extend the film-like mapping without clipping RAW highlight headroom.
                    const auto map = [this](float value) {
                        return value < 0.f || value > 65535.f ? value : camera_curve.lutToneCurve[value];
                    };
                    const float mapped_low = map(low), mapped_high = map(high);
                    const float slope = high > low ? (mapped_high - mapped_low) / (high - low) : 1.f;
                    r = mapped_low + (r - low) * slope;
                    g = mapped_low + (g - low) * slope;
                    b = mapped_low + (b - low) * slope;
                }
                r /= 65535.f;
                g /= 65535.f;
                b /= 65535.f;
            }
            p[0] = r;
            p[1] = g;
            p[2] = b;
            p[3] = 1.f;
        }
    }

    void copy_output(float* pixels, size_t count, uint32_t dw, uint32_t dh) {
        const int width = copy_rect[2], height = copy_rect[3];
        if (!output || !pixels || width <= 0 || height <= 0)
            throw std::runtime_error("Invalid rtengine output buffer");
        if (dw || dh) {
            if (!dw || !dh || dw > 4096 || dh > 4096 || width <= int(dw) || height <= int(dh) ||
                width > 2 * int(dw) || height > 2 * int(dh) || count != size_t(dw) * dh * 4)
                throw std::runtime_error("Invalid rtengine resize");
            auto& resize = std::max(dw, dh) <= 384 ? draft_resize : fit_resize;
            resize.run(width, height, dw, dh, pixels, [this](int y, float* row) { copy_row(y, row); });
            return;
        }
        if (count != size_t(width) * height * 4) throw std::runtime_error("Invalid rtengine output size");
#ifdef _OPENMP
#pragma omp parallel for schedule(static)
#endif
        for (int y = 0; y < height; ++y) copy_row(y, pixels + size_t(y) * width * 4);
    }
};
}

namespace rtengine {
OpenRoomNefDecoder openroomNefDecoder = nullptr;
}

extern "C" void openroom_rt_set_nef_decoder(OpenRoomNefDecoder decoder) {
    openroomNefDecoder = decoder;
}

extern "C" int openroom_rt_init(const char* data, const char* cache) {
    try {
        Diagnostics diagnostics;
        Gio::init();
        cache_wb = std::getenv("OPENROOM_CACHE_WB") != nullptr;
#ifdef _OPENMP
        preview_threads = std::min({8, omp_get_num_procs(), omp_get_max_threads()});
        omp_set_num_threads(4);
        omp_set_max_active_levels(1);
#endif
        auto& options = App::get().mut_options();
        // Cap per-tile scratch memory. Drafts still obey the lower OpenMP limit.
        options.rgbDenoiseThreadLimit = 6;
        options.rtSettings.verbose = false;
        options.rtSettings.enableLibRaw = true;
        options.rtSettings.iccDirectory = "";
        options.rtSettings.lensfunDbDirectory = "lensfun";
        options.rtSettings.metadata_xmp_sync = Settings::MetadataXmpSync::NONE;
        load_lens_names(data);
        rtengine::init(&options.rtSettings, data, cache, false);
        return 0;
    } catch (const std::exception& e) { last_error = e.what(); return -1; }
}
// A selected import keeps the first WB grid at background concurrency.
// The worker can later become the editor without reopening its sensor.
extern "C" void openroom_rt_set_preview_limits(int threads, int keep_wb) {
    cache_wb = keep_wb != 0;
#ifdef _OPENMP
    preview_threads = std::max(1, std::min({8, omp_get_num_procs(), threads}));
#endif
}
extern "C" void* openroom_rt_open(const char* path, const float* rgba, uint32_t width, uint32_t height, uint32_t bound) {
    try {
        Diagnostics diagnostics;
        return new Session(path, rgba, width, height, bound);
    } catch (const std::exception& e) { last_error = e.what(); return nullptr; }
}
extern "C" void* openroom_rt_reopen(void* session, uint32_t bound) {
    try {
        Diagnostics diagnostics;
        auto* previous = static_cast<Session*>(session);
        if (!previous || !previous->raw) throw std::runtime_error("Expected a decoded RAW");
        return new Session(nullptr, nullptr, 0, 0, bound, previous);
    } catch (const std::exception& e) { last_error = e.what(); return nullptr; }
}
extern "C" void openroom_rt_source_size(void* session, uint32_t* width, uint32_t* height) {
    if (!session || !width || !height) return;
    const auto* source = static_cast<const Session*>(session);
    *width = source->source_width;
    *height = source->source_height;
}
extern "C" int openroom_rt_render(void* session, const OpenRoomAdjustments* adjustments, OpenRoomFrame* frame) {
    return openroom_rt_render_view(session, adjustments, session ? static_cast<Session*>(session)->original_bound : 0, nullptr, frame);
}
extern "C" int openroom_rt_render_view(void* session, const OpenRoomAdjustments* adjustments, uint32_t bound, const uint32_t* region, OpenRoomFrame* frame) {
    try {
        Diagnostics diagnostics;
        if (!session || !adjustments || !frame || !std::memchr(adjustments->lens_model, 0, sizeof adjustments->lens_model)) throw std::runtime_error("Invalid rtengine request");
        static_cast<Session*>(session)->render(*adjustments, *frame, bound, region);
        return 0;
    } catch (const std::exception& e) { last_error = e.what(); return -1; }
}
extern "C" int openroom_rt_copy(void* session, float* pixels, size_t count) {
    return openroom_rt_copy_view(session, pixels, count, 0, 0);
}
extern "C" int openroom_rt_copy_view(void* session, float* pixels, size_t count, uint32_t width, uint32_t height) {
    try {
        if (!session) throw std::runtime_error("Invalid rtengine session");
        static_cast<Session*>(session)->copy_output(pixels, count, width, height);
        return 0;
    } catch (const std::exception& e) { last_error = e.what(); return -1; }
}
extern "C" void openroom_rt_close(void* session) { delete static_cast<Session*>(session); }
extern "C" const char* openroom_rt_camera(void* session) { return static_cast<Session*>(session)->camera.c_str(); }
extern "C" const char* openroom_rt_lens_candidate(void* session, size_t index, unsigned* flags) {
    if (!session || !flags) return nullptr;
    const auto& profiles = static_cast<Session*>(session)->lens_profiles;
    if (index >= profiles.size()) return nullptr;
    *flags = profiles[index].flags;
    return profiles[index].name.c_str();
}
extern "C" int openroom_rt_camera_matched(void* session) { return bool(static_cast<Session*>(session)->camera_curve); }
extern "C" int openroom_rt_auto_ca_supported(void* session) { return static_cast<Session*>(session)->auto_ca_supported; }
extern "C" const char* openroom_rt_error() { return last_error.c_str(); }

extern "C" double openroom_rt_raster_temperature(const char* source) {
    try {
        Diagnostics diagnostics;
        auto image = Exiv2::ImageFactory::open(source);
        if (!image.get()) return 0.;
        image->readMetadata();
        const auto& exif = image->exifData();
        const auto value = [&exif](const char* key) -> double {
            auto entry = exif.findKey(Exiv2::ExifKey(key));
            return entry != exif.end() && entry->count() == 1 ? entry->toFloat() : 0.;
        };
        // Canon/Fujifilm keep unused manual temperatures in auto-WB files.
        if (value("Exif.CanonSi.WhiteBalance") == 9) {
            for (const char* key : {"Exif.Canon.ColorTemperature", "Exif.CanonPr.ColorTemperature"}) {
                const double kelvin = value(key);
                if (kelvin >= 2000. && kelvin <= 60000.) return kelvin;
            }
        }
        if (value("Exif.Fujifilm.WhiteBalance") == 0xff0) {
            const double kelvin = value("Exif.Fujifilm.ColorTemperature");
            if (kelvin >= 2000. && kelvin <= 60000.) return kelvin;
        }
        for (const char* key : {"Exif.Pentax.ColorTemperature", "Exif.PentaxDng.ColorTemperature",
                               "Exif.OlympusCs.WhiteBalanceTemperature", "Exif.Sony1.ColorTemperature",
                               "Exif.Sony2.ColorTemperature"}) {
            const double kelvin = value(key);
            if (kelvin >= 2000. && kelvin <= 60000.) return kelvin;
        }
    } catch (const std::exception&) {
        // Optional or damaged metadata must not prevent image development.
    }
    return 0.;
}
