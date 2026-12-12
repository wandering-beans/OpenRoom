#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <unistd.h>
#include <mutex>
#include <cstring>

namespace {
// Only borrow whole VM pages. The synchronous packed kernel reads its input and
// writes a separate, disposable output. A failed in-place dispatch still needs a copy.
id<MTLBuffer> borrowPages(id<MTLDevice> device, void* bytes, size_t size, size_t capacity) {
    static const size_t page = getpagesize();
    if (!device.hasUnifiedMemory || uintptr_t(bytes) % page) return nil;
    const size_t rounded = (size + page - 1) / page * page;
    if (rounded > capacity || rounded > device.maxBufferLength) return nil;
    return [device newBufferWithBytesNoCopy:bytes length:rounded options:MTLResourceStorageModeShared deallocator:nil];
}

struct ColorGPU {
    id<MTLDevice> device;
    id<MTLCommandQueue> queue;
    id<MTLComputePipelineState> pipeline;
    id<MTLComputePipelineState> packedPipeline;
    id<MTLBuffer> transfer;
    id<MTLBuffer> preview;
    bool attempted = false;
    std::mutex mutex;

    bool initialize(const char* source, size_t length, const float* tables, size_t tableBytes) {
        if (attempted) return pipeline != nil;
        attempted = true;
        device = MTLCreateSystemDefaultDevice();
        if (!device) return false;
        queue = [device newCommandQueue];
        MTLCompileOptions* options = [MTLCompileOptions new];
        // The compatibility property also selects precise math on macOS 14.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        options.fastMathEnabled = NO;
#pragma clang diagnostic pop
        NSError* error = nil;
        NSString* text = [[NSString alloc] initWithBytes:source length:length encoding:NSUTF8StringEncoding];
        id<MTLLibrary> library = [device newLibraryWithSource:text options:options error:&error];
        id<MTLFunction> function = [library newFunctionWithName:@"correct_color"];
        if (function) pipeline = [device newComputePipelineStateWithFunction:function error:&error];
        id<MTLFunction> packed = [library newFunctionWithName:@"pack_preview"];
        if (packed) packedPipeline = [device newComputePipelineStateWithFunction:packed error:&error];
        transfer = [device newBufferWithBytes:tables length:tableBytes options:MTLResourceStorageModeShared];
        if (!queue || !transfer || !pipeline) {
            pipeline = nil;
            fprintf(stderr, "OpenRoom Metal unavailable: %s\n", error.localizedDescription.UTF8String ?: "resource allocation failed");
            return false;
        }
        fprintf(stderr, "OpenRoom Metal color processing: %s\n", device.name.UTF8String);
        return true;
    }
};
}

// The input is updated only after successful completion, so a failure can safely use the CPU.
extern "C" bool openroom_metal_color(
    float* pixels, size_t pixelBytes, const void* parameters, size_t parameterBytes,
    const float* tone, size_t toneBytes, const float* curves, size_t curveBytes,
    const float* transfer, size_t transferBytes, const char* source, size_t sourceBytes,
    const float* previewInput, uint8_t* rgba, uint32_t* histogram, size_t inputCapacity, size_t outputCapacity) {
    @autoreleasepool {
        static ColorGPU gpu;
        std::lock_guard<std::mutex> lock(gpu.mutex);
        if (!gpu.initialize(source, sourceBytes, transfer, transferBytes)
            || pixelBytes == 0 || pixelBytes > gpu.device.maxBufferLength) return false;
        id<MTLComputePipelineState> pipeline = previewInput ? gpu.packedPipeline : gpu.pipeline;
        if (!pipeline) return false;
        // Keep display-sized buffers; a full-resolution frame must not leave a large GPU cache behind.
        constexpr size_t retainedLimit = 32 * 1024 * 1024;
        id<MTLBuffer> image = previewInput ? borrowPages(gpu.device, const_cast<float*>(previewInput), pixelBytes, inputCapacity) : nil;
        const bool borrowedInput = image != nil;
        if (!image && pixelBytes <= retainedLimit) {
            if (!gpu.preview || gpu.preview.length < pixelBytes)
                gpu.preview = [gpu.device newBufferWithLength:pixelBytes options:MTLResourceStorageModeShared];
            image = gpu.preview;
        } else if (!image) {
            image = [gpu.device newBufferWithLength:pixelBytes options:MTLResourceStorageModeShared];
        }
        // Inactive read-only tables need a valid binding but no new buffer.
        id<MTLBuffer> toneBuffer = toneBytes == sizeof(float) ? gpu.transfer :
            [gpu.device newBufferWithBytes:tone length:toneBytes options:MTLResourceStorageModeShared];
        id<MTLBuffer> curveBuffer = curveBytes == sizeof(float) ? gpu.transfer :
            [gpu.device newBufferWithBytes:curves length:curveBytes options:MTLResourceStorageModeShared];
        if (!image || !toneBuffer || !curveBuffer) return false;
        id<MTLCommandBuffer> command = [gpu.queue commandBuffer];
        id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
        if (!command || !encoder) return false;
        const size_t count = pixelBytes / (4 * sizeof(float));
        id<MTLBuffer> output = nil, bins = nil;
        if (previewInput) {
            output = borrowPages(gpu.device, rgba, count * 4, outputCapacity);
            if (!output) output = [gpu.device newBufferWithLength:count * 4 options:MTLResourceStorageModeShared];
            bins = [gpu.device newBufferWithLength:768 * sizeof(uint32_t) options:MTLResourceStorageModeShared];
            if (!output || !bins) return false;
            memset(bins.contents, 0, bins.length);
            [encoder setBuffer:output offset:0 atIndex:5];
            [encoder setBuffer:bins offset:0 atIndex:6];
        }
        if (!borrowedInput) memcpy(image.contents, previewInput ?: pixels, pixelBytes);
        command.label = @"OpenRoom color correction";
        [encoder setComputePipelineState:pipeline];
        [encoder setBuffer:image offset:0 atIndex:0];
        [encoder setBytes:parameters length:parameterBytes atIndex:1];
        [encoder setBuffer:toneBuffer offset:0 atIndex:2];
        [encoder setBuffer:curveBuffer offset:0 atIndex:3];
        [encoder setBuffer:gpu.transfer offset:0 atIndex:4];
        NSUInteger threads = MIN(256, pipeline.maxTotalThreadsPerThreadgroup);
        [encoder dispatchThreadgroups:MTLSizeMake((count + threads - 1) / threads, 1, 1)
                threadsPerThreadgroup:MTLSizeMake(threads, 1, 1)];
        [encoder endEncoding];
        [command commit];
        [command waitUntilCompleted];
        if (command.status != MTLCommandBufferStatusCompleted) return false;
        if (previewInput) {
            if (output.contents != rgba) memcpy(rgba, output.contents, count * 4);
            memcpy(histogram, bins.contents, bins.length);
        } else memcpy(pixels, image.contents, pixelBytes);
        return true;
    }
}
