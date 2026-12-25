// The depth model behind a small C interface: ncnn on its own Vulkan device,
// or on the CPU. One thread at a time.
#include "fpdepth.h"

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <string>
#include <vector>

#include <command.h>
#include <gpu.h>
#include <net.h>

namespace {
double now_ms() {
    using namespace std::chrono;
    return duration<double, std::milli>(steady_clock::now().time_since_epoch()).count();
}
}

struct fpd_model {
    ncnn::Net net;
    int w = 0, h = 0;
    bool gpu = false;
    // Blobs the run stops at, so the headset's own drawing gets the GPU in between.
    std::vector<int> stops;
    int in = -1, out = -1;
#if NCNN_VULKAN
    ncnn::VkAllocator* blobs = nullptr;
    ncnn::VkAllocator* staging = nullptr;
#endif
    std::vector<float> parts;
};

extern "C" fpd_model* fpd_open(const char* param, const char* bin, int w, int h, int gpu, int threads,
                               int slices, char* err, int err_len) {
    auto fail = [&](const char* why) -> fpd_model* {
        if (err && err_len > 0) snprintf(err, err_len, "%s", why);
        return nullptr;
    };
    auto* m = new fpd_model;
    m->w = w;
    m->h = h;
#if NCNN_VULKAN
    if (gpu) {
        ncnn::create_gpu_instance();
        m->gpu = ncnn::get_gpu_count() > 0;
    }
#endif
    ncnn::Option& o = m->net.opt;
    o.num_threads = threads > 0 ? threads : 2;
    o.use_vulkan_compute = m->gpu;
    o.use_fp16_packed = true;
    o.use_fp16_storage = true;
    // What each run may cut corners on, for comparing: 16-bit arithmetic (a)
    // and Winograd convolutions (w).
    const char* mode = getenv("FPD_MODE");
    const std::string how = mode ? mode : "aw";
    o.use_fp16_arithmetic = how.find('a') != std::string::npos;
    o.use_winograd_convolution = how.find('w') != std::string::npos;
    if (m->net.load_param(param) != 0) {
        delete m;
        return fail("reading the model's layers failed");
    }
    if (m->net.load_model(bin) != 0) {
        delete m;
        return fail("reading the model's weights failed");
    }
    const auto& layers = m->net.layers();
    const auto& ins = m->net.input_indexes();
    const auto& outs = m->net.output_indexes();
    if (ins.size() != 1 || outs.size() != 1) {
        delete m;
        return fail("the model's input or output isn't as expected");
    }
    m->in = ins[0];
    m->out = outs[0];
#if NCNN_VULKAN
    if (m->gpu) {
        const ncnn::VulkanDevice* dev = m->net.vulkan_device();
        m->blobs = dev->acquire_blob_allocator();
        m->staging = dev->acquire_staging_allocator();
        // Stop after layers the whole graph passes through: ones whose output
        // is cut by a Split or is a convolution's, spread evenly.
        if (slices > 1) {
            std::vector<int> convs;
            for (const ncnn::Layer* l : layers)
                if (l->type == "Convolution" && l->tops.size() == 1) convs.push_back(l->tops[0]);
            for (int i = 1; i < slices; i++) {
                size_t at = convs.size() * i / slices;
                if (at < convs.size()) m->stops.push_back(convs[at]);
            }
        }
    }
#endif
    return m;
}

extern "C" int fpd_on_gpu(const fpd_model* m) { return m->gpu; }

extern "C" const char* fpd_device(const fpd_model* m) {
#if NCNN_VULKAN
    if (m->gpu) return m->net.vulkan_device()->info.device_name();
#endif
    return "CPU";
}

extern "C" int fpd_run(fpd_model* m, const unsigned char* rgba, float* out, float* ms) {
    const double t0 = now_ms();
    ncnn::Mat in = ncnn::Mat::from_pixels(rgba, ncnn::Mat::PIXEL_RGBA2RGB, m->w, m->h);
    if (in.empty()) return -1;
    const float scale[3] = {1 / 255.f, 1 / 255.f, 1 / 255.f};
    in.substract_mean_normalize(nullptr, scale);
    ncnn::Extractor ex = m->net.create_extractor();
    ex.set_light_mode(true);
    ncnn::Mat depth;
    m->parts.clear();
#if NCNN_VULKAN
    if (m->gpu) {
        ex.set_blob_vkallocator(m->blobs);
        ex.set_workspace_vkallocator(m->blobs);
        ex.set_staging_vkallocator(m->staging);
        const ncnn::VulkanDevice* dev = m->net.vulkan_device();
        if (ex.input(m->in, in) != 0) return -2;
        std::vector<ncnn::VkMat> kept;
        double last = now_ms();
        for (int stop : m->stops) {
            ncnn::VkCompute cmd(dev);
            ncnn::VkMat part;
            if (ex.extract(stop, part, cmd) != 0) return -3;
            if (cmd.submit_and_wait() != 0) return -4;
            kept.push_back(part);
            const double t = now_ms();
            m->parts.push_back(float(t - last));
            last = t;
        }
        if (ex.extract(m->out, depth) != 0) return -5;
        m->parts.push_back(float(now_ms() - last));
    } else
#endif
    {
        if (ex.input(m->in, in) != 0) return -2;
        if (ex.extract(m->out, depth) != 0) return -5;
    }
    if (depth.w * depth.h * depth.c != m->w * m->h) return -6;
    for (int y = 0; y < m->h; y++) {
        const float* row = depth.dims == 1 ? (const float*)depth + y * m->w : depth.channel(0).row(y);
        memcpy(out + y * m->w, row, m->w * sizeof(float));
    }
    if (ms) *ms = float(now_ms() - t0);
    return 0;
}

extern "C" int fpd_parts(const fpd_model* m, float* ms, int max) {
    int n = 0;
    for (float p : m->parts)
        if (n < max) ms[n++] = p;
    return n;
}

extern "C" void fpd_close(fpd_model* m) {
    if (!m) return;
#if NCNN_VULKAN
    if (m->gpu) {
        const ncnn::VulkanDevice* dev = m->net.vulkan_device();
        if (m->blobs) dev->reclaim_blob_allocator(m->blobs);
        if (m->staging) dev->reclaim_staging_allocator(m->staging);
    }
#endif
    delete m;
}
