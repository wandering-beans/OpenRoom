// Shared by the Metal, Direct3D and Vulkan color kernels. Matches Shape::weight.
#ifdef __METAL_VERSION__
#include <metal_stdlib>
using namespace metal;
#endif
float local_mask_weight(uint kind, float2 xy, float3 encoded, float4 ends, float4 controls, float4 target, bool invert) {
    float2 delta = ends.zw - ends.xy;
    float2 offset = xy - ends.xy;
    float feather = max(controls.y, 0.001f);
    float weight;
    if (kind == 1u) {
        delta.x *= controls.x;
        offset.x *= controls.x;
        float length2 = dot(delta, delta);
        weight = length2 < 1e-10f ? 0.f : clamp(1.f - dot(offset, delta) / length2, 0.f, 1.f);
    } else if (kind == 2u) {
        offset = float2(offset.x * target.y + offset.y * target.x / controls.x,
                        offset.y * target.y - offset.x * target.x * controls.x);
        weight = clamp((1.f - length(offset / max(abs(delta), float2(0.001f, 0.001f)))) / feather, 0.f, 1.f);
    } else if (kind == 3u) {
        float light = dot(encoded, float3(0.2126f, 0.7152f, 0.0722f));
        float edge = controls.y * 0.25f;
        weight = clamp((light - target.x + edge) / max(edge, 0.001f), 0.f, 1.f)
               * clamp((target.y + edge - light) / max(edge, 0.001f), 0.f, 1.f);
    } else {
        float distance = length(encoded - target.xyz) / sqrt(3.f);
        weight = clamp((1.f - distance / target.w) / feather, 0.f, 1.f);
    }
    weight *= controls.z;
    return (invert ? 1.f - weight : weight) * controls.w;
}
