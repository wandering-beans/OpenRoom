// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from RawTherapee rtengine/ipsharpen.cc
// Copyright (c) 2004-2010 Gabor Horvath <hgabor@rawtherapee.com>
#pragma once

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <memory>
#include "rtengine/gauss.h"
#include "rtengine/improcfun.h"
#include "rtengine/imagefloat.h"
#include "rtengine/jaggedarray.h"
#include "rtengine/labimage.h"
#include "rtengine/rt_algo.h"
#include "rtengine/rt_math.h"

// OpenRoom uses RawTherapee's standard USM only (ipsharpen.cc). Gaussian
// filtering is recursive: cutting the source at a viewport edge changes
// pixels. Keep the original Lab projection in place of the full RGB result,
// and apply the amount and Lab-to-RGB conversion only to the requested tile.
struct PreviewSharpen {
    using Plane = rtengine::JaggedArray<float>;
    using Rect = std::array<int, 4>;
    const int width, height, skip;
    std::unique_ptr<rtengine::Imagefloat> rgb;
    std::unique_ptr<rtengine::Imagefloat> noise_overview;
    std::unique_ptr<rtengine::LabImage> converted;
    std::unique_ptr<Plane> blurred, blend;
    Rect support{};
    double radius = 0., contrast = 0.;

    PreviewSharpen(std::unique_ptr<rtengine::Imagefloat> input, int scale)
        : width(input->getWidth()), height(input->getHeight()), skip(scale), rgb(std::move(input)) {}

    static bool supports(int width, int height, const uint32_t* region) {
        if (width < 8 || height < 8) return false;
        if (!region) return size_t(width) * height <= 8000000;
        // Include both vector-alignment margins even for a narrow vertical strip.
        return uint64_t(region[0]) + region[2] <= uint32_t(width) &&
               uint64_t(region[1]) + region[3] <= uint32_t(height) &&
               (uint64_t(region[2]) + 6) * region[3] <= 32 * 1024 * 1024;
    }

    // lab2rgb uses a four-pixel vector loop with a scalar tail. Align the
    // requested range to use the same arithmetic at the right sensor edge.
    static Rect aligned(const uint32_t* region, int width, int height) {
        if (!region) return {0, 0, width, height};
        const int x = int(region[0]) & ~3;
        return {x, int(region[1]), std::min(width, (int(region[0] + region[2]) + 3) & ~3) - x, int(region[3])};
    }

    std::unique_ptr<rtengine::Imagefloat> render(rtengine::ImProcFunctions& functions,
            const rtengine::procparams::SharpeningParams& p, const Rect& rect) {
        // A reduced drag can finish before the full-size input is ever needed.
        if (rgb) {
            std::unique_ptr<rtengine::LabImage> image(new rtengine::LabImage(width, height));
            functions.rgb2lab(*rgb, *image, "sRGB");
            converted = std::move(image);
            rgb.reset();
        }
        auto& lab = *converted;
        // Limit each retained plane to 128 MiB, including a margin for panning.
        // Changing masking must not invalidate the Gaussian, or vice versa.
        const Rect all{0, 0, lab.W, lab.H};
        if (rect[0] < support[0] || rect[1] < support[1] ||
            rect[0] + rect[2] > support[0] + support[2] || rect[1] + rect[3] > support[1] + support[3]) {
            blurred.reset();
            blend.reset();
            const int x = std::max(0, rect[0] - 1024), y = std::max(0, rect[1] - 1024);
            support = {x, y, std::min(lab.W, rect[0] + rect[2] + 1024) - x,
                              std::min(lab.H, rect[1] + rect[3] + 1024) - y};
            if (size_t(support[2]) * support[3] > 32 * 1024 * 1024) support = rect;
        }
        const Rect& keep = support;
        auto retain = [&](std::unique_ptr<Plane> input) {
            if (keep == all) return input;
            std::unique_ptr<Plane> tile(new Plane(keep[2], keep[3]));
            for (int y = 0; y < keep[3]; ++y)
                std::copy_n((*input)[keep[1] + y] + keep[0], keep[2], (*tile)[y]);
            return tile;
        };
        if (p.contrast == 0 || p.amount < 1) {
            blend.reset();
        } else if (!blend || contrast != p.contrast) {
            blend.reset();
            std::unique_ptr<Plane> mask(new Plane(lab.W, lab.H));
            float threshold = p.contrast / 100.;
            rtengine::buildBlendMask(lab.L, *mask, lab.W, lab.H, threshold);
            blend = retain(std::move(mask));
            contrast = p.contrast;
        }
        if (p.amount >= 1 && (!blurred || radius != p.radius)) {
            blurred.reset();
            std::unique_ptr<Plane> blur(new Plane(lab.W, lab.H));
#ifdef _OPENMP
#pragma omp parallel
#endif
            {
                gaussianBlur(lab.L, *blur, lab.W, lab.H, p.radius);
            }
            blurred = retain(std::move(blur));
            radius = p.radius;
        }
        rtengine::LabImage adjusted(rect[2], rect[3]);
#ifdef _OPENMP
#pragma omp parallel for schedule(static)
#endif
        for (int y = 0; y < rect[3]; ++y) {
            const int row = rect[1] + y;
            const int offset = rect[0] - keep[0];
            std::copy_n(lab.a[row] + rect[0], rect[2], adjusted.a[y]);
            std::copy_n(lab.b[row] + rect[0], rect[2], adjusted.b[y]);
            for (int x = 0; x < rect[2]; ++x) {
                const float value = lab.L[row][rect[0] + x];
                if (p.amount < 1) {
                    adjusted.L[y][x] = value;
                    continue;
                }
                const float diff = value - (*blurred)[row - keep[1]][offset + x];
                const float weight = blend ? (*blend)[row - keep[1]][offset + x] : 1.f;
                const float delta = p.threshold.multiply<float, float, float>(
                    std::min(std::fabs(diff), 2000.f), p.amount * diff * 0.01f);
                adjusted.L[y][x] = rtengine::intp(weight, value + delta, value);
            }
        }
        std::unique_ptr<rtengine::Imagefloat> output(new rtengine::Imagefloat(rect[2], rect[3]));
        functions.lab2rgb(adjusted, *output, "sRGB");
        return output;
    }
};
