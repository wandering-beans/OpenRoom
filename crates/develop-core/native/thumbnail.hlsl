// Match image::imageops::thumbnail's integer box average for RGB8/RGBA8 downsampling.
Buffer<uint> samples : register(t0); // R8_UINT, including tightly packed three-channel input
RWStructuredBuffer<uint> result : register(u0);
cbuffer Sizes : register(b0) {
    uint2 sourceSize;
    uint2 outputSize;
    uint channels;
    float xRatio, yRatio;
    uint padding;
};

[numthreads(8, 8, 1)]
void thumbnail(uint3 thread : SV_DispatchThreadID) {
    uint2 pos = thread.xy;
    if (any(pos >= outputSize)) return;
    precise float2 ratio = float2(xRatio, yRatio);
    precise float2 first = float2(pos) * ratio;
    precise float2 last = first + ratio;
    uint2 begin = min((uint2)ceil(first), sourceSize - 1);
    uint2 end = min((uint2)ceil(last), sourceSize);
    uint4 sum = 0;
    for (uint y = begin.y; y < end.y; ++y) {
        uint i = (y * sourceSize.x + begin.x) * channels;
        for (uint x = begin.x; x < end.x; ++x, i += channels) {
            sum.rgb += uint3(samples[i], samples[i + 1], samples[i + 2]);
            if (channels == 4) sum.a += samples[i + 3];
        }
    }
    uint n = (end.x - begin.x) * (end.y - begin.y);
    uint4 q = (sum + n / 2) / n;
    result[pos.y * outputSize.x + pos.x] =
        q.r | (q.g << 8) | (q.b << 16) | ((channels == 4 ? q.a : 255u) << 24);
}
