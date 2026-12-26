// Shared by Metal, Direct3D and Vulkan. The CPU defines the illuminant, matrix
// and interpolated DCP table once per edit. This pass stays in scene linear RGB.
#ifdef __METAL_VERSION__
#define DCP_TABLE device const float*
#else
#define DCP_TABLE StructuredBuffer<float>
#endif

float3 recover_channels(float3 rgb, float3 neutral) {
    if (max(rgb.r, max(rgb.g, rgb.b)) < 0.96f) return rgb;
    float3 balanced = rgb / neutral;
    float3 w = clamp((1.f - rgb) * 25.f, 0.f, 1.f);
    float total = w.r + w.g + w.b;
    float sum = dot(w, balanced);
    float peak = max(balanced.r, max(balanced.g, balanced.b));
    float estimate = total < 1.f ? sum + (1.f - total) * peak : sum / total;
    return rgb + (1.f - w) * max(estimate * neutral - rgb, 0.f);
}

float3 dcp_entry(DCP_TABLE cells, uint i) {
    return float3(cells[i * 3], cells[i * 3 + 1], cells[i * 3 + 2]);
}

float3 dcp_plane(DCP_TABLE cells, uint3 size, uint3 pos, float2 f) {
    uint a = (pos.z * size.x + pos.x) * size.y + pos.y;
    uint b = (pos.z * size.x + (pos.x + 1u) % size.x) * size.y + pos.y;
    float3 low_a = dcp_entry(cells, a), low_b = dcp_entry(cells, b);
    if (pos.y == 0u) { low_a.z = 1.f; low_b.z = 1.f; }
    float3 first = low_a * (1.f - f.y) + dcp_entry(cells, a + 1u) * f.y;
    float3 second = low_b * (1.f - f.y) + dcp_entry(cells, b + 1u) * f.y;
    return first * (1.f - f.x) + second * f.x;
}

float3 dcp_color(float3 rgb, uint3 size, DCP_TABLE cells) {
    float v = max(rgb.r, max(rgb.g, rgb.b));
    if (v <= 1e-10f) return rgb;
    float d = v - min(rgb.r, min(rgb.g, rgb.b));
    if (d <= v * 1e-6f) return rgb;
    float s = d / v;
    float h = v == rgb.r ? (rgb.g - rgb.b) / d :
              v == rgb.g ? (rgb.b - rgb.r) / d + 2.f : (rgb.r - rgb.g) / d + 4.f;
    if (h < 0.f) h += 6.f;
    float3 p = float3(h * float(size.x) / 6.f, min(s, 1.f) * float(size.y - 1u),
                      min(v, 1.f) * float(size.z - 1u));
    if (p.x >= float(size.x)) p.x = 0.f;
    uint3 i = uint3(uint(p.x), min(uint(p.y), size.y - 2u), uint(p.z));
    float3 f = p - float3(i);
    float3 map = dcp_plane(cells, size, i, f.xy);
    if (i.z + 1u < size.z) {
        i.z += 1u;
        map = map * (1.f - f.z) + dcp_plane(cells, size, i, f.xy) * f.z;
    }
    h += map.x / 60.f;
    h -= 6.f * floor(h / 6.f);
    v *= map.z;
    float c = v * clamp(s * map.y, 0.f, 1.f);
    float x = c * (1.f - abs(h - floor(h * 0.5f) * 2.f - 1.f));
    float3 out_rgb = h < 1.f ? float3(c, x, 0.f) : h < 2.f ? float3(x, c, 0.f) :
                     h < 3.f ? float3(0.f, c, x) : h < 4.f ? float3(0.f, x, c) :
                     h < 5.f ? float3(x, 0.f, c) : float3(c, 0.f, x);
    return out_rgb + (v - c);
}
#undef DCP_TABLE
