RWStructuredBuffer<uint> preview : register(u1);
groupshared uint bins[768];

uint preview_byte(float value) {
    precise float scaled = (value < 1.f ? max(value, 0.f) : 1.f) * 255.f;
    uint base = (uint)scaled;
    return base + (uint)((scaled - (float)base) >= 0.5f);
}

[numthreads(256, 1, 1)]
void pack_preview(uint3 thread : SV_DispatchThreadID, uint lane : SV_GroupIndex) {
    uint capacity, stride;
    pixels.GetDimensions(capacity, stride);
    uint count = min(capacity, p.dimensions_flags.x * p.dimensions_flags.y - p.dimensions_flags.w);
    uint index = thread.x + thread.y * (65535u * 256u);
    bins[lane] = bins[256 + lane] = bins[512 + lane] = 0;
    GroupMemoryBarrierWithGroupSync();
    if (index < count) {
        float4 v = pixels[index];
        correct_pixel(v, p.dimensions_flags.w + index);
        uint4 q = uint4(preview_byte(v.r), preview_byte(v.g), preview_byte(v.b), preview_byte(v.a));
        preview[index] = q.r | (q.g << 8) | (q.b << 16) | (q.a << 24);
        if (q.a != 0) {
            InterlockedAdd(bins[q.r], 1);
            InterlockedAdd(bins[256 + q.g], 1);
            InterlockedAdd(bins[512 + q.b], 1);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    for (uint i = lane; i < 768; i += 256)
        if (bins[i]) InterlockedAdd(preview[capacity + i], bins[i]);
}
