// Synchronous color compute. Never modify the caller's pixels until readback succeeds.
#define NOMINMAX
#include <d3d11.h>
#include <d3dcompiler.h>
#include <dxgi1_6.h>
#include <wrl/client.h>
#include <algorithm>
#include <cstdio>
#include <cstring>
#include <cstdint>
#include <array>
#include <memory>
#include <mutex>
#include <new>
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
    ComPtr<ID3D11Buffer> parameters;
    ComPtr<ID3D11ShaderResourceView> transferView;
    ImageBuffers preview, packed;
    ImageBuffers draft, draftPacked;
    // Packed previews only read these input tiles. Keep one immutable frame per worker.
    std::array<ImageBuffers, 6> resident;
    uint64_t residentGeneration = 0;
    bool deviceAttempted = false, deviceLost = false, colorAttempted = false;
    bool shaderAttempted[3] = {};
    std::mutex mutex;

    void releaseInput() {
        resident = {};
        residentGeneration = 0;
    }

    HRESULT createShader(Kernel kernel, const char* source, size_t length, ID3D11ComputeShader** output) {
#ifdef OPENROOM_PRECOMPILED_D3D
        struct Binary { const BYTE* code; size_t size; };
        const Binary binaries[] = {{correct_color, sizeof(correct_color)}, {pack_preview, sizeof(pack_preview)},
                                   {thumbnail, sizeof(thumbnail)}};
        const auto binary = binaries[static_cast<size_t>(kernel)];
        return device->CreateComputeShader(binary.code, binary.size, nullptr, output);
#else
        ComPtr<ID3DBlob> code, error;
        const char* entries[] = {"correct_color", "pack_preview", "thumbnail"};
        const char* entry = entries[static_cast<size_t>(kernel)];
        const HRESULT compiled = D3DCompile(source, length, "OpenRoom color.hlsl", nullptr, nullptr, entry, "cs_5_0",
                              D3DCOMPILE_IEEE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &error);
        if (FAILED(compiled)) {
            if (error) std::fprintf(stderr, "OpenRoom Direct3D shader: %s\n", static_cast<const char*>(error->GetBufferPointer()));
            return compiled;
        }
        return device->CreateComputeShader(code->GetBufferPointer(), code->GetBufferSize(), nullptr, output);
#endif
    }
    bool ensureShader(Kernel kernel, const char* source, size_t length, ComPtr<ID3D11ComputeShader>& output) {
        auto& attempted = shaderAttempted[static_cast<size_t>(kernel)];
        if (attempted) return output != nullptr;
        const HRESULT result = createShader(kernel, source, length, &output);
        attempted = result != E_OUTOFMEMORY;
        if (!attempted) releaseInput();
        return SUCCEEDED(result);
    }
    HRESULT table(const float* data, size_t bytes, ComPtr<ID3D11ShaderResourceView>& view) {
        D3D11_BUFFER_DESC desc = {};
        desc.ByteWidth = static_cast<UINT>(bytes);
        desc.Usage = D3D11_USAGE_IMMUTABLE;
        desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
        desc.MiscFlags = D3D11_RESOURCE_MISC_BUFFER_STRUCTURED;
        desc.StructureByteStride = sizeof(float);
        D3D11_SUBRESOURCE_DATA initial = {data, 0, 0};
        ComPtr<ID3D11Buffer> buffer;
        const HRESULT result = device->CreateBuffer(&desc, &initial, &buffer);
        if (FAILED(result)) return result;
        return device->CreateShaderResourceView(buffer.Get(), nullptr, &view);
    }
    HRESULT createDevice() {
        ComPtr<IDXGIFactory6> factory;
        HRESULT result = CreateDXGIFactory1(IID_PPV_ARGS(&factory));
        if (FAILED(result)) return result;
        HRESULT unavailable = DXGI_ERROR_UNSUPPORTED;
        // Prefer the discrete GPU on hybrid laptops, but try the integrated GPU if needed.
        for (UINT index = 0; ; ++index) {
            ComPtr<IDXGIAdapter1> adapter;
            result = factory->EnumAdapterByGpuPreference(index, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                                                         IID_PPV_ARGS(&adapter));
            if (FAILED(result)) return result == DXGI_ERROR_NOT_FOUND ? unavailable : result;
            DXGI_ADAPTER_DESC1 description = {};
            if (FAILED(adapter->GetDesc1(&description)) || (description.Flags & DXGI_ADAPTER_FLAG_SOFTWARE)) continue;
            const D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_11_0};
            result = D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0,
                                       levels, 1, D3D11_SDK_VERSION, &device, nullptr, &context);
            if (SUCCEEDED(result)) {
                std::fprintf(stderr, "OpenRoom Direct3D preview processing: %ls\n", description.Description);
                break;
            }
            if (result == E_OUTOFMEMORY) unavailable = result;
        }
        result = device.As(&completion);
        if (FAILED(result)) return result;
        completed = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        return completed ? S_OK : HRESULT_FROM_WIN32(GetLastError());
    }
    bool initializeDevice() {
        if (!deviceAttempted) {
            const HRESULT result = createDevice();
            deviceAttempted = result != E_OUTOFMEMORY && result != HRESULT_FROM_WIN32(ERROR_NOT_ENOUGH_MEMORY);
            if (FAILED(result)) {
                completion.Reset();
                context.Reset();
                device.Reset();
            }
        }
        return completed != nullptr && !deviceLost;
    }
    bool initializeColor(const float* tables, size_t tableBytes) {
        if (!initializeDevice()) return false;
        if (colorAttempted) return parameters != nullptr;
        D3D11_BUFFER_DESC desc = {};
        desc.ByteWidth = 32 * 16;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
        HRESULT result = table(tables, tableBytes, transferView);
        if (SUCCEEDED(result)) result = device->CreateBuffer(&desc, nullptr, &parameters);
        colorAttempted = result != E_OUTOFMEMORY;
        if (FAILED(result)) transferView.Reset();
        return SUCCEEDED(result);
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
        if (FAILED(device->CreateBuffer(&desc, nullptr, &buffers.image))) return false;
        if (FAILED(device->CreateUnorderedAccessView(buffers.image.Get(), nullptr, &buffers.view))) {
            buffers.image.Reset();
            return false;
        }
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
            deviceLost = result != E_OUTOFMEMORY || FAILED(device->GetDeviceRemovedReason());
            context->ClearState();
            releaseInput();
            preview = {};
            packed = {};
            draft = {};
            draftPacked = {};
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
extern "C" void openroom_d3d_release_input() {
    ColorGPU& gpu = sharedGPU();
    std::lock_guard<std::mutex> lock(gpu.mutex);
    gpu.releaseInput();
}

extern "C" bool openroom_gpu_color(
    float* pixels, size_t pixelBytes, const void* parameters, size_t parameterBytes,
    const float* tone, size_t toneBytes, const float* curves, size_t curveBytes,
    const float* transfer, size_t transferBytes, const char* source, size_t sourceBytes,
    const float* previewInput, unsigned char* rgba, unsigned* histogram, uint64_t inputGeneration) {
    const float* input = rgba ? previewInput : pixels;
    if (!input || !parameters || !tone || !curves || !transfer || !source
        || parameterBytes != 32 * 16 || pixelBytes == 0 || pixelBytes % 16
        || pixelBytes > 120000000ULL * 16 || transferBytes != (4097 + 3 * 65537) * 4
        || sourceBytes == 0 || (rgba == nullptr) != (histogram == nullptr)) return false;
    UINT dimensions[4];
    std::memcpy(dimensions, parameters, sizeof(dimensions));
    if (dimensions[0] == 0 || dimensions[1] == 0
        || static_cast<unsigned long long>(dimensions[0]) * dimensions[1] != pixelBytes / 16
        || toneBytes != ((dimensions[2] & 1) ? 4097 * 4 : 4)
        || ((dimensions[2] & (1u << 18)) ? (curveBytes < 12 || curveBytes > 8 * 4097 * 4)
            : curveBytes != ((dimensions[2] & 1024) ? 8 * 4097 * 4 : (dimensions[2] & 240) ? 4 * 4097 * 4 : 4))) return false;
    ColorGPU& gpu = sharedGPU();
    std::lock_guard<std::mutex> lock(gpu.mutex);
    auto& shader = rgba ? gpu.pack : gpu.shader;
    if (!gpu.initializeColor(transfer, transferBytes)
        || !gpu.ensureShader(rgba ? Kernel::Pack : Kernel::Color, source, sourceBytes, shader)) return false;
    // Stream both large float edits and packed previews through display-sized
    // buffers. A 100 MP float input and readback would otherwise reserve 3.2 GB.
    constexpr UINT displayBytes = 32 * 1024 * 1024;
    const UINT capacity = rgba || pixelBytes > 128 * 1024 * 1024
        ? std::min(static_cast<UINT>(pixelBytes), displayBytes) : static_cast<UINT>(pixelBytes);
    // Never leave a partially corrected image for the CPU fallback after device loss.
    std::unique_ptr<float[]> staged;
    if (!rgba && pixelBytes > capacity) {
        staged.reset(new (std::nothrow) float[pixelBytes / sizeof(float)]);
        if (!staged) return false;
    }
    ImageBuffers full;
    const bool fitsResident = pixelBytes <= gpu.resident.size() * size_t(displayBytes);
    if (!fitsResident) gpu.releaseInput();
    // A zoom draft uses the same shader as the full photo. Isolate its small
    // buffers so that moving a slider keeps the sharp input and readback alive.
    const bool draft = rgba && dimensions[0] <= 384 && dimensions[1] <= 384;
    bool retain = rgba && !draft && inputGeneration && fitsResident;
    const bool reuse = retain && gpu.residentGeneration == inputGeneration;
    ImageBuffers& scratch = draft ? gpu.draft : (capacity <= displayBytes ? gpu.preview : full);
    ImageBuffers& packed = draft ? gpu.draftPacked : gpu.packed;
    const UINT packedBytes = capacity / 4;
    constexpr UINT histogramBytes = 768 * sizeof(UINT);
    auto& resultBuffer = rgba ? packed : scratch;
    ComPtr<ID3D11ShaderResourceView> toneView, curveView;
    if ((rgba && !gpu.allocate(packed, packedBytes + histogramBytes, sizeof(UINT)))
        || (!rgba && !gpu.allocate(scratch, capacity, 4 * sizeof(float)))
        || !gpu.ensureReadback(resultBuffer)
        || (toneBytes > 4 && FAILED(gpu.table(tone, toneBytes, toneView)))
        || (curveBytes > 4 && FAILED(gpu.table(curves, curveBytes, curveView)))) {
        gpu.releaseInput();
        return false;
    }
    // Reserve required output resources before spending remaining memory on reusable input.
    if (retain && !reuse) {
        gpu.residentGeneration = 0;
        size_t index = 0;
        for (size_t pos = 0; pos < pixelBytes; pos += capacity, ++index) {
            const UINT bytes = static_cast<UINT>(std::min<size_t>(capacity, pixelBytes - pos));
            if (!gpu.allocate(gpu.resident[index], bytes, 4 * sizeof(float))) {
                gpu.releaseInput();
                retain = false;
                break;
            }
        }
        for (; index < gpu.resident.size(); ++index) gpu.resident[index] = {};
    }
    if (rgba && !retain && !gpu.allocate(scratch, capacity, 4 * sizeof(float))) {
        gpu.releaseInput();
        return false;
    }
    // Inactive lookup tables can bind the existing read-only transfer buffer.
    ID3D11ShaderResourceView* views[] = {
        toneView ? toneView.Get() : gpu.transferView.Get(),
        curveView ? curveView.Get() : gpu.transferView.Get(), gpu.transferView.Get()
    };
    ID3D11Buffer* constants[] = {gpu.parameters.Get()};
    UINT tileParameters[32 * 4];
    std::memcpy(tileParameters, parameters, sizeof(tileParameters));
    UINT totals[768] = {};
    const UINT zeros[768] = {};
    for (UINT offset = 0; offset < pixelBytes; offset += capacity) {
        const UINT bytes = std::min(capacity, static_cast<UINT>(pixelBytes) - offset);
        const D3D11_BOX tile = {0, 0, 0, bytes, 1, 1};
        ImageBuffers& image = retain ? gpu.resident[offset / capacity] : scratch;
        ID3D11UnorderedAccessView* output[] = {image.view.Get(), rgba ? packed.view.Get() : nullptr};
        if (!reuse) gpu.context->UpdateSubresource(image.image.Get(), 0, &tile, input + offset / sizeof(float), 0, 0);
        // dimensions_flags.w carries the global pixel index for masks, grain and vignette.
        tileParameters[3] = offset / 16;
        gpu.context->UpdateSubresource(gpu.parameters.Get(), 0, nullptr, tileParameters, 0, 0);
        if (rgba) {
            const UINT binOffset = image.bytes / 4;
            const D3D11_BOX tail = {binOffset, 0, 0, binOffset + histogramBytes, 1, 1};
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
            const auto* bins = reinterpret_cast<const UINT*>(data + image.bytes / 4);
            for (UINT i = 0; i < 768; ++i) totals[i] += bins[i];
        } else {
            float* destination = staged ? staged.get() : pixels;
            std::memcpy(destination + offset / sizeof(float), mapped.pData, bytes);
        }
        gpu.context->Unmap(resultBuffer.readback.Get(), 0);
    }
    if (retain) gpu.residentGeneration = inputGeneration;
    if (staged) std::memcpy(pixels, staged.get(), pixelBytes);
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
