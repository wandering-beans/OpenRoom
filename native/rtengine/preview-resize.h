// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <algorithm>
#include <cmath>
#include <memory>
#include <stdexcept>
#include <vector>
#ifdef _OPENMP
#include <omp.h>
#endif

#if defined(__GNUC__) && !defined(__clang__)
#pragma GCC push_options
#pragma GCC optimize ("fp-contract=off")
#endif

// Match fast_image_resize's Lanczos3, including f64 weights and the f32 rounding
// between passes. Only opaque reductions of at most 2x on both axes reach here.
class PreviewResize {
    static constexpr int taps = 12;
    struct Kernel {
        int start, len;
        double weights[taps];
    };
    std::vector<Kernel> columns, rows;
    int source_width = 0, source_height = 0;

    static double sinc(double x) {
        if (x == 0.) return 1.;
        const double a = x * 3.14159265358979323846;
        return std::sin(a) / a;
    }
    static std::vector<Kernel> kernels(int input, int output) {
#ifdef __clang__
#pragma clang fp contract(off)
#endif
        const double scale = double(input) / output, radius = 3. * scale, inv = 1. / scale;
        std::vector<Kernel> result(output);
        for (int i = 0; i < output; ++i) {
            const double center = (i + .5) * scale;
            auto& k = result[i];
            k.start = std::max(0, int(std::floor(center - radius)));
            const int end = std::min(input, int(std::ceil(center + radius)));
            double sum = 0.;
            for (int p = k.start; p < end; ++p) {
                const double x = (p - (center - .5)) * inv;
                if (x < -3. || x >= 3.) {
                    if (p == k.start) ++k.start;
                    continue;
                }
                const double w = sinc(x) * sinc(x / 3.);
                if (k.len == taps) throw std::runtime_error("Unexpected Lanczos kernel width");
                k.weights[k.len++] = w;
                sum += w;
            }
            for (int j = 0; j < k.len; ++j) k.weights[j] /= sum;
        }
        return result;
    }
    static void horizontal(const float* src, float* dst, const std::vector<Kernel>& columns) {
#ifdef __clang__
#pragma clang fp contract(off)
#endif
        for (const auto& k : columns) {
            double sum[4]{};
            for (int i = 0; i < k.len; ++i) {
                const float* p = src + (k.start + i) * 4;
                for (int c = 0; c < 4; ++c) sum[c] += p[c] * k.weights[i];
            }
            for (int c = 0; c < 4; ++c) *dst++ = float(sum[c]);
        }
    }
    static void vertical(const float* filtered, float* dst, int stride, const Kernel& k) {
#ifdef __clang__
#pragma clang fp contract(off)
#endif
        const float* lines[taps];
        for (int i = 0; i < k.len; ++i) lines[i] = filtered + (k.start + i) % taps * stride;
        int x = 0;
        for (; x + 16 <= stride; x += 16) {
            double sum[16]{};
            for (int i = 0; i < k.len; ++i)
                for (int j = 0; j < 16; ++j) sum[j] += lines[i][x + j] * k.weights[i];
            for (int j = 0; j < 16; ++j) dst[x + j] = float(sum[j]);
        }
        for (; x < stride; ++x) {
            double sum = 0.;
            for (int i = 0; i < k.len; ++i) sum += lines[i][x] * k.weights[i];
            dst[x] = float(sum);
        }
    }
public:
    template<class Copy>
    void run(int sw, int sh, int dw, int dh, float* dest, Copy copy) {
        if (source_width != sw || columns.size() != size_t(dw)) columns = kernels(sw, dw);
        source_width = sw;
        if (source_height != sh || rows.size() != size_t(dh)) rows = kernels(sh, dh);
        source_height = sh;
        const int stride = dw * 4, scratch = sw * 4 + taps * stride;
#ifdef _OPENMP
        const int threads = std::min(dh, omp_get_max_threads());
#else
        const int threads = 1;
#endif
        std::unique_ptr<float[]> scratchpad(new float[size_t(threads) * scratch]);
#ifdef _OPENMP
#pragma omp parallel for schedule(static) num_threads(threads)
#endif
        for (int band = 0; band < threads; ++band) {
            float* row = scratchpad.get() + band * scratch;
            float* filtered = row + sw * 4;
            const int top = dh * band / threads, bottom = dh * (band + 1) / threads;
            int next = rows[top].start;
            for (int y = top; y < bottom; ++y) {
                const auto& k = rows[y];
                while (next < k.start + k.len) {
                    copy(next, row);
                    horizontal(row, filtered + next % taps * stride, columns);
                    ++next;
                }
                vertical(filtered, dest + y * stride, stride, k);
            }
        }
    }
};
#if defined(__GNUC__) && !defined(__clang__)
#pragma GCC pop_options
#endif
