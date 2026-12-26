// Layout matches engine/sensor/metal.rs. One thread integrates one RGB sample
// from the native mosaic, without a full-size demosaic or intermediate textures.
struct SensorSite { uint channel; float black, scale; };
struct SensorParameters {
    uint4 source, active;
    uint width, height, stride, period;
    uint orientation, first_sample, pad[2];
    SensorSite sites[36];
    float4 neutral;
};

uint sensor_output(constant SensorParameters& p, uint2 id) {
    uint x = (p.orientation & 2u) ? p.width - 1 - id.x : id.x;
    uint y = (p.orientation & 4u) ? p.height - 1 - id.y : id.y;
    return (p.orientation & 1u) ? x * p.height + y : y * p.width + x;
}

kernel void reduce_sensor(device const ushort *raw [[buffer(0)]],
                          constant SensorParameters& p [[buffer(1)]],
                          device float4 *out [[buffer(2)]],
                          uint2 id [[thread_position_in_grid]]) {
    if (id.x >= p.width || id.y >= p.height) return;
    float2 scale = float2(p.source.zw) / float2(p.width, p.height);
    float2 extent = max(scale * 0.85f, p.period == 2u ? 2.f : 2.5f);
    float2 center = (float2(id) + 0.5f) * scale - 0.5f;
    uint2 first = uint2(max(ceil(center - extent), 0.f));
    uint2 last = min(uint2(center + extent) + 1, p.source.zw);
    float3 sum = 0.f, weights = 0.f;
    float green_sq = 0.f;
    for (uint j = first.y; j < last.y; ++j) {
        float v = max(0.f, extent.y - abs(float(j) - center.y));
        uint y = p.source.y + j;
        for (uint i = first.x; i < last.x; ++i) {
            float weight = v * max(0.f, extent.x - abs(float(i) - center.x));
            uint x = p.source.x + i;
            SensorSite site = p.sites[(y % 6) * 6 + x % 6];
            float value = (float(raw[y * p.stride + x - p.first_sample]) - site.black) * site.scale;
            weights[site.channel] += weight;
            sum[site.channel] += weight * value;
            if (site.channel == 1u) green_sq += weight * value * value;
        }
    }
    float3 rgb = sum / max(weights, 1e-12f);
    // The shared preview filter uses green variance and restores opaque alpha.
    float variance = max(green_sq / max(weights.g, 1e-12f) - rgb.g * rgb.g, 0.f);
    out[id.y * p.width + id.x] = float4(rgb, variance);
}

// A two-pixel halo around a 16×8 tile keeps both directions of the
// 1:2:2:2:1 chroma filter in threadgroup memory.
uint reflected_index(int position, uint length) {
    uint i = abs(position);
    return i < length ? i : min(uint(abs(int(2 * (length - 1)) - int(i))), length - 1);
}

float3 chroma_blur(float3 a, float3 b, float3 c, float3 d, float3 e) {
    return (a + e) + 2.f * (b + d + c);
}

float sensor_light(float4 v, float fraction) {
    return max(0.01f, v.g + fraction * ((v.r - v.g) + (v.b - v.g)));
}

kernel void filter_sensor(device const float4 *input [[buffer(0)]],
                          constant SensorParameters& p [[buffer(1)]],
                          device float4 *out [[buffer(2)]],
                          uint2 id [[thread_position_in_grid]],
                          uint2 tid [[thread_position_in_threadgroup]]) {
    threadgroup float3 patch[20 * 12], horizontal[16 * 12];
    float fraction = p.period == 2u ? 0.25f : 2.f / 9.f;
    uint lane = tid.y * 16 + tid.x;
    int2 origin = int2(id - tid) - 2;
    for (uint i = lane; i < 20 * 12; i += 128) {
        uint x = reflected_index(origin.x + int(i % 20), p.width);
        uint y = reflected_index(origin.y + int(i / 20), p.height);
        float4 v = input[y * p.width + x];
        float weight = 1.f / (v.a + 0.0001f);
        patch[i] = float3(v.r - v.g, sensor_light(v, fraction), v.b - v.g) * weight;
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
    for (uint i = lane; i < 16 * 12; i += 128) {
        uint j = (i / 16) * 20 + i % 16;
        horizontal[i] = chroma_blur(patch[j], patch[j+1], patch[j+2], patch[j+3], patch[j+4]);
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (id.x >= p.width || id.y >= p.height) return;
    float4 v = input[id.y * p.width + id.x];
    float3 guide = chroma_blur(horizontal[lane], horizontal[lane+16], horizontal[lane+32],
                               horizontal[lane+48], horizontal[lane+64]);
    float scale = sensor_light(v, fraction) / guide.g;
    float dr = guide.r * scale - (v.r - v.g), db = guide.b * scale - (v.b - v.g);
    float spread = max(0.f, max(dr, db)) - min(0.f, min(dr, db));
    float threshold = min(6.f, 36.f * float(p.width * p.height) / float(p.source.z * p.source.w));
    float keep = min(1.f, spread * spread / (threshold * v.a + 1e-12f));
    float blend = 1.f - keep * keep * keep;
    float offset = fraction * (dr + db);
    float3 rgb = v.rgb + blend * (float3(dr, 0.f, db) - offset);
    out[sensor_output(p, id)] = float4(rgb * p.neutral.rgb, 1.f);
}

// The CPU and GPU use the same neighbor positions and weights. Each group
// reconstructs a 16x16 block from a 24x24 patch, including its four-pixel halo.
struct SensorTaps { int4 offsets; float4 weights; };
struct Interpolation {
    SensorParameters image;
    SensorTaps taps[108];
    short axes[36];
};

uint wrap_site(int position, uint start, uint end, uint period) {
    if (position < int(start)) return start + uint(position - int(start) + 2 * int(period)) % period;
    if (uint(position) >= end) return end - period + (uint(position) - end) % period;
    return uint(position);
}

uint site_index(int2 pos) {
    uint2 xy = uint2(pos + 6);
    return (xy.y % 6) * 6 + xy.x % 6;
}

float2 green_direction(threadgroup const float *v, int i, int step) {
    float laplace = (v[i] - v[i - 2*step]) + (v[i] - v[i + 2*step]);
    return float2(0.5f * (v[i-step] + v[i+step]) + 0.25f * laplace,
                  abs(v[i-step] - v[i+step]) + abs(laplace) + 1e-5f);
}

// Same two directions and color support as sensor::xtrans_green.
float xtrans_green(threadgroup const float *v, int n, int axis) {
    int a = abs(axis) == 1 ? 24 : 1;
    int up = n + axis, down = n - axis, upper = up + axis, bottom = down - axis;
    float center = v[n], top = v[upper];
    float left = v[n-a], right = v[n+a], far_left = v[n-2*a], far_right = v[n+2*a];
    float curve = (left + right) - (far_left + far_right);
    float h = 0.5f * (left + right) + curve / 6.f;
    float dx = abs(left - right) + 0.5f * (abs(far_left - far_right) + abs(curve)) + 1e-5f;
    float low = 0.5f * (v[bottom-a] + v[bottom+a]);
    float g = (2.f * v[up] + v[bottom]) / 3.f + 0.25f * ((center - top) + (center - low));
    float dy = abs(v[up] - v[bottom]) + abs(center - top) + abs(center - low) + 1e-5f;
    float delta = (h * dy + g * dx) / (dx + dy) - center;
    float greens = left + right + v[up] + 0.5f * (v[down-a] + v[down+a])
                   + 0.5f * (v[upper-a] + v[upper+a])
                   + 0.5f * (v[bottom] + 0.5f * (v[bottom-2*a] + v[bottom+2*a]));
    float guide = (greens - (center + 2.f * (top + low) + 0.5f * (v[up-2*a] + v[up+2*a]))) / 6.f;
    float confidence = max(guide * sign(delta), 0.f) + 0.125f * abs(delta);
    float variation = dx * dy / (dx + dy);
    float strength = min(1.f, confidence / (0.75f * variation));
    float chroma = abs(delta) + 1e-5f;
    float excess = max(abs(delta) - 1.5f * abs(guide), 0.f);
    float alias = 8.f * excess / chroma * min(1.f, variation / (0.75f * chroma));
    return center + delta * strength / (1.f + alias * alias);
}

kernel void demosaic_sensor(device const ushort *raw [[buffer(0)]],
                            constant Interpolation& params [[buffer(1)]],
                            device float4 *out [[buffer(2)]],
                            uint2 id [[thread_position_in_grid]],
                            uint2 tid [[thread_position_in_threadgroup]]) {
    constant SensorParameters& p = params.image;
    int2 start = int2(p.source.xy + id - tid) - 4;
    uint lane = tid.y * 16 + tid.x;
    threadgroup float data[24 * 24];
    threadgroup float green[24 * 24];
    for (uint i = lane; i < 24 * 24; i += 256) {
        uint x = wrap_site(start.x + int(i % 24), p.active.x, p.active.z, p.period);
        uint y = wrap_site(start.y + int(i / 24), p.active.y, p.active.w, p.period);
        SensorSite site = p.sites[(y % 6) * 6 + x % 6];
        data[i] = (float(raw[y * p.stride + x - p.first_sample]) - site.black) * site.scale;
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
    for (uint i = lane; i < 20 * 20; i += 256) {
        int2 local = int2(i % 20, i / 20) + 2;
        int n = local.y * 24 + local.x;
        uint site = site_index(start + local);
        if (p.sites[site].channel == 1) {
            green[n] = data[n];
        } else if (p.period == 2) {
            float2 h = green_direction(data, n, 1);
            float2 v = green_direction(data, n, 24);
            float delta = (h.x * v.y + v.x * h.y) / (h.y + v.y) - data[n];
            green[n] = data[n] + delta * min(1.f, abs(delta) * (h.y + v.y) / (0.75f * h.y * v.y));
        } else if (params.axes[site]) {
            green[n] = xtrans_green(data, n, params.axes[site]);
        } else {
            SensorTaps t = params.taps[site * 3 + 1];
            float sum = 0.f, norm = 0.f;
            for (uint k = 0; k < 4; ++k) {
                sum += t.weights[k] * data[n + t.offsets[k]];
                norm += t.weights[k];
            }
            green[n] = sum / max(norm, 1e-9f);
        }
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (id.x >= p.width || id.y >= p.height) return;
    int n = int(tid.y + 4) * 24 + int(tid.x + 4);
    uint site = site_index(int2(p.source.xy + id));
    float4 rgb = float4(data[n], green[n], data[n], 1.f);
    for (uint c = 0; c <= 2; c += 2) {
        if (c == p.sites[site].channel) continue;
        SensorTaps t = params.taps[site * 3 + c];
        float sum = 0.f, norm = 0.f;
        for (uint k = 0; k < 4; ++k) {
            int m = n + t.offsets[k];
            float w = t.weights[k] / (0.002f + abs(green[n] - green[m]));
            sum += w * (data[m] - green[m]);
            norm += w;
        }
        rgb[c] = green[n] + sum / max(norm, 1e-9f);
    }
    out[sensor_output(p, id)] = rgb * p.neutral;
}

// Lens coordinates always refer to the entire oriented sensor. The source and
// output textures can each be a different window into that canvas.
struct LensParameters {
    uint4 source, output;
    uint2 canvas;
    float2 center;
    float norm, zoom, unit, vignette_radius;
    float distortion[5], tca[6], vignette[3];
    float2 shift;
};

kernel void correct_lens(device const float4 *src [[buffer(0)]],
                         constant LensParameters& p [[buffer(1)]],
                         device float4 *out [[buffer(2)]],
                         uint2 id [[thread_position_in_grid]]) {
    if (any(id >= p.output.zw)) return;
    uint2 xy = id + p.output.xy;
    float2 d = float2(xy) - p.center;
    float radius = sqrt(d.x*d.x + d.y*d.y) * p.norm;
    float r = (p.zoom * radius) * p.unit;
    constant float *k = p.distortion;
    float s = p.zoom * (k[0] + r*(k[1] + r*(k[2] + r*(k[3] + r*k[4]))));
    float t = s * radius * p.unit;
    constant float *ca = p.tca;
    float3 scale = float3(s*(ca[0] + t*(ca[1] + t*ca[2])) + p.shift.x, s,
                          s*(ca[3] + t*(ca[4] + t*ca[5])) + p.shift.y);
    float a = s * radius * p.vignette_radius;
    float rr = a * a;
    constant float *v = p.vignette;
    float gain = 1.f / clamp(1.f + rr*(v[0] + rr*(v[1] + rr*v[2])), 0.125f, 4.f);
    uint pitch = p.source.z;
    // RAW carries lens gain to the camera pass. Raster alpha is unchanged.
    uint2 local = xy - p.source.xy;
    float4 result = src[local.y * pitch + local.x];
    result.a *= gain;
    for (uint c = 0; c < 3; ++c) {
        float2 point = clamp(p.center + d * scale[c], float2(0), float2(p.canvas - 1u));
        float2 f = point - floor(point);
        uint2 lo = min(max(uint2(point), p.source.xy) - p.source.xy, p.source.zw - 1u);
        uint2 hi = min(lo + 1u, p.source.zw - 1u);
        float top = src[lo.y * pitch + lo.x][c];
        float bottom = src[hi.y * pitch + lo.x][c];
        top += f.x * (src[lo.y * pitch + hi.x][c] - top);
        bottom += f.x * (src[hi.y * pitch + hi.x][c] - bottom);
        result[c] = top + f.y * (bottom - top);
    }
    out[id.y * p.output.z + id.x] = result;
}

// Apply the camera's monotone response to the two extremes of each RGB
// triple. Preserve hue and scene values beyond the last sample.
struct Exposure {
    uint width, height;
    float gain;
    float values[8193];
};

// An export and narrow pan strips use the Rust in-place pass. Rounding the
// multiply before the add keeps a cached Metal tile identical at the seam.
#pragma clang fp contract(off)
float camera_response(float x, constant Exposure& p) {
    float t = min(x, 1.f) * 8192.f;
    uint i = min(uint(t), 8191u);
    return p.values[i] + (t - float(i)) * (p.values[i+1] - p.values[i]) + max(0.f, x - 1.f);
}

kernel void expose_raw(device const float4 *src [[buffer(0)]],
                       constant Exposure& p [[buffer(1)]],
                       device float4 *out [[buffer(2)]],
                       uint2 id [[thread_position_in_grid]]) {
    if (id.x >= p.width || id.y >= p.height) return;
    uint i = id.y * p.width + id.x;
    float4 v = src[i];
    float3 rgb = max(v.rgb * p.gain, 0.f);
    float lo = min(rgb.r, min(rgb.g, rgb.b)), hi = max(rgb.r, max(rgb.g, rgb.b));
    float base = camera_response(lo, p);
    float slope = (camera_response(hi, p) - base) / max(hi - lo, 1e-8f);
    out[i] = float4(base + (rgb - lo) * slope, v.a);
}

struct GaussianFilter {
    uint width, height, radius;
    float weights[40];
};

inline float4 gaussian_axis(device const float4 *input, constant GaussianFilter &f,
                            uint i, uint pos, uint last, uint step) {
    float4 sum = input[i] * f.weights[0];
    for (uint d = f.radius; d != 0; --d) {
        float4 pair = input[i - min(d, pos) * step] + input[i + min(d, last - pos) * step];
        sum = fma(pair, float4(f.weights[d]), sum);
    }
    return sum;
}

kernel void gaussian_rows(device const float4 *input [[buffer(0)]],
                          constant GaussianFilter &f [[buffer(1)]],
                          device float4 *output [[buffer(2)]], uint2 at [[thread_position_in_grid]]) {
    if (at.x >= f.width || at.y >= f.height) return;
    uint i = at.y * f.width + at.x;
    output[i] = gaussian_axis(input, f, i, at.x, f.width - 1, 1);
}

kernel void gaussian_columns(device const float4 *input [[buffer(0)]],
                             constant GaussianFilter &f [[buffer(1)]],
                             device float4 *output [[buffer(2)]], uint2 at [[thread_position_in_grid]]) {
    if (at.x >= f.width || at.y >= f.height) return;
    uint i = at.y * f.width + at.x;
    output[i] = gaussian_axis(input, f, i, at.y, f.height - 1, f.width);
}
