// Synchronous color compute. Never modify the caller's pixels until readback succeeds.
#define NOMINMAX
#include <d3d11.h>
#include <d3dcompiler.h>
#include <dxgi1_6.h>
#include <wrl/client.h>
#include <algorithm>
#include <cstdio>
#include <cstring>
#include <mutex>
#ifdef OPENROOM_PRECOMPILED_D3D
#include "correct_color.h"
#include "pack_preview.h"
#include "thumbnail.h"
#endif

using Microsoft::WRL::ComPtr;
namespace {
enum class Kernel { Color, Pack, Thumbnail };
struct ImageBuffers {
    ComPtr<ID3D11Buffer> image, readback;
    ComPtr<ID3D11UnorderedAccessView> view;
    UINT bytes = 0;
};
struct ColorGPU {
    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11DeviceContext> context;
    ComPtr<IDXGIDevice2> completion;
    HANDLE completed = nullptr;
    ~ColorGPU() { if (completed) CloseHandle(completed); }
    ComPtr<ID3D11ComputeShader> shader, pack, scale;
    ComPtr<ID3D11Buffer> transfer, parameters;
    ComPtr<ID3D11ShaderResourceView> transferView;
    ImageBuffers preview, packed;
    bool deviceAttempted = false, deviceLost = false, colorAttempted = false;
    bool shaderAttempted[3] = {};
    std::mutex mutex;

    bool createShader(Kernel kernel, const char* source, size_t length, ID3D11ComputeShader** output) {
#ifdef OPENROOM_PRECOMPILED_D3D
        struct Binary { const BYTE* code; size_t size; };
        const Binary binaries[] = {{correct_color, sizeof(correct_color)}, {pack_preview, sizeof(pack_preview)},
                                   {thumbnail, sizeof(thumbnail)}};
        const auto binary = binaries[static_cast<size_t>(kernel)];
        return SUCCEEDED(device->CreateComputeShader(binary.code, binary.size, nullptr, output));
#else
        ComPtr<ID3DBlob> code, error;
        const char* entries[] = {"correct_color", "pack_preview", "thumbnail"};
        const char* entry = entries[static_cast<size_t>(kernel)];
        if (FAILED(D3DCompile(source, length, "OpenRoom color.hlsl", nullptr, nullptr, entry, "cs_5_0",
                              D3DCOMPILE_IEEE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &error))) {
            if (error) std::fprintf(stderr, "OpenRoom Direct3D shader: %s\n", static_cast<const char*>(error->GetBufferPointer()));
            return false;
        }
        return SUCCEEDED(device->CreateComputeShader(code->GetBufferPointer(), code->GetBufferSize(), nullptr, output));
#endif
    }
    bool ensureShader(Kernel kernel, const char* source, size_t length, ComPtr<ID3D11ComputeShader>& output) {
        auto& attempted = shaderAttempted[static_cast<size_t>(kernel)];
        if (attempted) return output != nullptr;
        attempted = true;
        return createShader(kernel, source, length, &output);
    }
    bool table(const float* data, size_t bytes, ComPtr<ID3D11Buffer>& buffer,
               ComPtr<ID3D11ShaderResourceView>& view) {
        D3D11_BUFFER_DESC desc = {};
        desc.ByteWidth = static_cast<UINT>(bytes);
        desc.Usage = D3D11_USAGE_IMMUTABLE;
        desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
        desc.MiscFlags = D3D11_RESOURCE_MISC_BUFFER_STRUCTURED;
        desc.StructureByteStride = sizeof(float);
        D3D11_SUBRESOURCE_DATA initial = {data, 0, 0};
        return SUCCEEDED(device->CreateBuffer(&desc, &initial, &buffer))
            && SUCCEEDED(device->CreateShaderResourceView(buffer.Get(), nullptr, &view));
    }
    bool initializeDevice() {
        if (deviceAttempted) return completed != nullptr && !deviceLost;
        deviceAttempted = true;
        ComPtr<IDXGIFactory6> factory;
        if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) return false;
        // Prefer the discrete GPU on hybrid laptops, but try the integrated GPU if needed.
        for (UINT index = 0; ; ++index) {
            ComPtr<IDXGIAdapter1> adapter;
            if (FAILED(factory->EnumAdapterByGpuPreference(index, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                                                          IID_PPV_ARGS(&adapter)))) break;
            DXGI_ADAPTER_DESC1 description = {};
            if (FAILED(adapter->GetDesc1(&description)) || (description.Flags & DXGI_ADAPTER_FLAG_SOFTWARE)) continue;
            const D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_11_0};
            if (SUCCEEDED(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0,
                          levels, 1, D3D11_SDK_VERSION, &device, nullptr, &context))) {
                std::fprintf(stderr, "OpenRoom Direct3D preview processing: %ls\n", description.Description);
                break;
            }
        }
        if (!device || FAILED(device.As(&completion))) return false;
        completed = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        return completed != nullptr;
    }
    bool initializeColor(const float* tables, size_t tableBytes) {
        if (!initializeDevice()) return false;
        if (colorAttempted) return parameters != nullptr;
        colorAttempted = true;
        if (!table(tables, tableBytes, transfer, transferView)) return false;
        D3D11_BUFFER_DESC desc = {};
        desc.ByteWidth = 31 * 16;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
        return SUCCEEDED(device->CreateBuffer(&desc, nullptr, &parameters));
    }
    bool allocate(ImageBuffers& buffers, UINT bytes, UINT stride) {
        if (buffers.bytes == bytes) return true;
        buffers = {};
        D3D11_BUFFER_DESC desc = {};
        desc.ByteWidth = bytes;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = D3D11_BIND_UNORDERED_ACCESS;
        desc.MiscFlags = D3D11_RESOURCE_MISC_BUFFER_STRUCTURED;
        desc.StructureByteStride = stride;
        if (FAILED(device->CreateBuffer(&desc, nullptr, &buffers.image))
            || FAILED(device->CreateUnorderedAccessView(buffers.image.Get(), nullptr, &buffers.view))) return false;
        buffers.bytes = bytes;
        return true;
    }
    bool ensureReadback(ImageBuffers& buffers) {
        if (buffers.readback) return true;
        D3D11_BUFFER_DESC desc = {};
        desc.ByteWidth = buffers.bytes;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        return SUCCEEDED(device->CreateBuffer(&desc, nullptr, &buffers.readback));
    }
    bool mapResult(ImageBuffers& buffers, D3D11_MAPPED_SUBRESOURCE& mapped) {
        context->CopyResource(buffers.readback.Get(), buffers.image.Get());
        // Driver completion events avoid timer-granularity delays and CPU polling.
        HRESULT result = completion->EnqueueSetEvent(completed);
        if (SUCCEEDED(result) && WaitForSingleObject(completed, 5000) != WAIT_OBJECT_0)
            result = DXGI_ERROR_DEVICE_HUNG;
        if (SUCCEEDED(result)) result = device->GetDeviceRemovedReason();
        if (SUCCEEDED(result))
            result = context->Map(buffers.readback.Get(), 0, D3D11_MAP_READ, 0, &mapped);
        if (FAILED(result)) {
            std::fprintf(stderr, "OpenRoom Direct3D readback failed: 0x%08lx; using CPU\n", static_cast<unsigned long>(result));
            // A lost or stalled device stays on CPU until the resident worker is restarted.
            deviceLost = true;
            context->ClearState();
            preview = {};
            packed = {};
            return false;
        }
        return true;
    }
};
ColorGPU& sharedGPU() {
    static ColorGPU gpu;
    return gpu;
}
}
extern "C" bool openroom_d3d_color(
    float* pixels, size_t pixelBytes, const void* parameters, size_t parameterBytes,
    const float* tone, size_t toneBytes, const float* curves, size_t curveBytes,
    const float* transfer, size_t transferBytes, const char* source, size_t sourceBytes,
    const float* previewInput, unsigned char* rgba, unsigned* histogram) {
    const float* input = rgba ? previewInput : pixels;
    if (!input || !parameters || !tone || !curves || !transfer || !source
        || parameterBytes != 31 * 16 || pixelBytes == 0 || pixelBytes % 16
        || pixelBytes > 64000000ULL * 16 || toneBytes % 4 || curveBytes % 4
        || toneBytes < 4 || toneBytes > 4097 * 4 || curveBytes < 4 * 4097 * 4
        || curveBytes > 8 * 4097 * 4 || transferBytes != (4097 + 3 * 65537) * 4
        || sourceBytes == 0 || (rgba == nullptr) != (histogram == nullptr)) return false;
    UINT dimensions[4];
    std::memcpy(dimensions, parameters, sizeof(dimensions));
    if (dimensions[0] == 0 || dimensions[1] == 0
        || static_cast<unsigned long long>(dimensions[0]) * dimensions[1] != pixelBytes / 16
        || ((dimensions[2] & 1) && toneBytes != 4097 * 4)
        || ((dimensions[2] & 1024) && curveBytes != 8 * 4097 * 4)) return false;
    ColorGPU& gpu = sharedGPU();
    std::lock_guard<std::mutex> lock(gpu.mutex);
    auto& shader = rgba ? gpu.pack : gpu.shader;
    if (!gpu.initializeColor(transfer, transferBytes)
        || !gpu.ensureShader(rgba ? Kernel::Pack : Kernel::Color, source, sourceBytes, shader)) return false;
    // A 50 MP RGBA32F upload and its packed result would reserve over 1 GB at once.
    // Stream packed previews through display-sized buffers, including the staging copy.
    constexpr UINT displayBytes = 32 * 1024 * 1024;
    const UINT capacity = rgba ? std::min(static_cast<UINT>(pixelBytes), displayBytes) : static_cast<UINT>(pixelBytes);
    ImageBuffers full;
    ImageBuffers& image = capacity <= displayBytes ? gpu.preview : full;
    ImageBuffers& packed = gpu.packed;
    const UINT packedBytes = capacity / 4;
    constexpr UINT histogramBytes = 768 * sizeof(UINT);
    if (rgba && !gpu.allocate(packed, packedBytes + histogramBytes, sizeof(UINT))) return false;
    if (!gpu.allocate(image, capacity, 4 * sizeof(float))) return false;
    auto& resultBuffer = rgba ? packed : image;
    if (!gpu.ensureReadback(resultBuffer)) return false;
    ComPtr<ID3D11Buffer> toneBuffer, curveBuffer;
    ComPtr<ID3D11ShaderResourceView> toneView, curveView;
    if (!gpu.table(tone, toneBytes, toneBuffer, toneView)
        || !gpu.table(curves, curveBytes, curveBuffer, curveView)) return false;
    ID3D11ShaderResourceView* views[] = {toneView.Get(), curveView.Get(), gpu.transferView.Get()};
    ID3D11Buffer* constants[] = {gpu.parameters.Get()};
    ID3D11UnorderedAccessView* output[] = {image.view.Get(), rgba ? packed.view.Get() : nullptr};
    UINT tileParameters[31 * 4];
    std::memcpy(tileParameters, parameters, sizeof(tileParameters));
    UINT totals[768] = {};
    const UINT zeros[768] = {};
    for (UINT offset = 0; offset < pixelBytes; offset += capacity) {
        const UINT bytes = std::min(capacity, static_cast<UINT>(pixelBytes) - offset);
        const D3D11_BOX tile = {0, 0, 0, bytes, 1, 1};
        gpu.context->UpdateSubresource(image.image.Get(), 0, &tile, input + offset / sizeof(float), 0, 0);
        // dimensions_flags.w carries the global pixel index for masks, grain and vignette.
        tileParameters[3] = offset / 16;
        gpu.context->UpdateSubresource(gpu.parameters.Get(), 0, nullptr, tileParameters, 0, 0);
        if (rgba) {
            const D3D11_BOX tail = {packedBytes, 0, 0, packedBytes + histogramBytes, 1, 1};
            gpu.context->UpdateSubresource(packed.image.Get(), 0, &tail, zeros, 0, 0);
        }
        gpu.context->CSSetConstantBuffers(0, 1, constants);
        gpu.context->CSSetShaderResources(0, 3, views);
        gpu.context->CSSetUnorderedAccessViews(0, 2, output, nullptr);
        gpu.context->CSSetShader(shader.Get(), nullptr, 0);
        const UINT groups = (bytes / 16 + 255) / 256;
        gpu.context->Dispatch(std::min(groups, 65535u), (groups + 65534) / 65535, 1);
        ID3D11UnorderedAccessView* emptyOutput[] = {nullptr, nullptr};
        ID3D11ShaderResourceView* emptyViews[] = {nullptr, nullptr, nullptr};
        gpu.context->CSSetUnorderedAccessViews(0, 2, emptyOutput, nullptr);
        gpu.context->CSSetShaderResources(0, 3, emptyViews);
        D3D11_MAPPED_SUBRESOURCE mapped = {};
        if (!gpu.mapResult(resultBuffer, mapped)) return false;
        if (rgba) {
            const auto* data = static_cast<const unsigned char*>(mapped.pData);
            std::memcpy(rgba + offset / 4, data, bytes / 4);
            const auto* bins = reinterpret_cast<const UINT*>(data + packedBytes);
            for (UINT i = 0; i < 768; ++i) totals[i] += bins[i];
        } else {
            std::memcpy(pixels, mapped.pData, bytes);
        }
        gpu.context->Unmap(resultBuffer.readback.Get(), 0);
    }
    if (rgba) std::memcpy(histogram, totals, histogramBytes);
    return true;
}

extern "C" bool openroom_d3d_thumbnail(
    const unsigned char* pixels, size_t inputBytes, UINT width, UINT height, UINT channels,
    unsigned char* rgba, size_t outputBytes, UINT outWidth, UINT outHeight,
    const char* source, size_t sourceBytes) {
    if (!pixels || !rgba || !source || !sourceBytes || (channels != 3 && channels != 4)
        || !outWidth || !outHeight || outWidth > 1600 || outHeight > 1600
        || width < outWidth || height < outHeight || width > 64 * outWidth || height > 64 * outHeight
        || inputBytes != static_cast<size_t>(width) * height * channels || inputBytes > (1u << 27)
        || outputBytes != static_cast<size_t>(outWidth) * outHeight * 4) return false;

    ColorGPU& gpu = sharedGPU();
    std::unique_lock<std::mutex> lock(gpu.mutex, std::try_to_lock);
    if (!lock || !gpu.initializeDevice()
        || !gpu.ensureShader(Kernel::Thumbnail, source, sourceBytes, gpu.scale)) return false;
    D3D11_BUFFER_DESC desc = {};
    desc.ByteWidth = static_cast<UINT>(inputBytes);
    desc.Usage = D3D11_USAGE_IMMUTABLE;
    desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
    D3D11_SUBRESOURCE_DATA data = {pixels, 0, 0};
    ComPtr<ID3D11Buffer> input, constants;
    ComPtr<ID3D11ShaderResourceView> samples;
    D3D11_SHADER_RESOURCE_VIEW_DESC view = {};
    view.Format = DXGI_FORMAT_R8_UINT;
    view.ViewDimension = D3D11_SRV_DIMENSION_BUFFER;
    view.Buffer.NumElements = desc.ByteWidth;
    if (FAILED(gpu.device->CreateBuffer(&desc, &data, &input))
        || FAILED(gpu.device->CreateShaderResourceView(input.Get(), &view, &samples))) return false;

    struct Sizes {
        UINT width, height, outWidth, outHeight, channels;
        float xRatio, yRatio;
        UINT padding;
    } sizes = {width, height, outWidth, outHeight, channels,
               float(width) / float(outWidth), float(height) / float(outHeight), 0};
    static_assert(sizeof(Sizes) == 32);
    desc.ByteWidth = sizeof(sizes);
    desc.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
    data.pSysMem = &sizes;
    if (FAILED(gpu.device->CreateBuffer(&desc, &data, &constants))
        || !gpu.allocate(gpu.packed, static_cast<UINT>(outputBytes), sizeof(UINT))
        || !gpu.ensureReadback(gpu.packed)) return false;

    gpu.context->CSSetShader(gpu.scale.Get(), nullptr, 0);
    gpu.context->CSSetShaderResources(0, 1, samples.GetAddressOf());
    gpu.context->CSSetConstantBuffers(0, 1, constants.GetAddressOf());
    gpu.context->CSSetUnorderedAccessViews(0, 1, gpu.packed.view.GetAddressOf(), nullptr);
    gpu.context->Dispatch((outWidth + 7) / 8, (outHeight + 7) / 8, 1);
    gpu.context->ClearState();

    D3D11_MAPPED_SUBRESOURCE mapped = {};
    if (!gpu.mapResult(gpu.packed, mapped)) return false;
    std::memcpy(rgba, mapped.pData, outputBytes);
    gpu.context->Unmap(gpu.packed.readback.Get(), 0);
    return true;
}
