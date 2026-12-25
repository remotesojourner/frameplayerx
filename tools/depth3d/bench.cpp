// fpdbench PARAM BIN W H GPU THREADS SLICES RUNS [every_ms] [in.rgba out.f32]
#include "fpdepth.h"

#include <algorithm>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <thread>
#include <vector>

int main(int argc, char** argv) {
    if (argc < 9) return 2;
    const int w = atoi(argv[3]), h = atoi(argv[4]), runs = atoi(argv[8]);
    const int every = argc > 9 ? atoi(argv[9]) : 0;
    char err[256] = "";
    auto t0 = std::chrono::steady_clock::now();
    fpd_model* m = fpd_open(argv[1], argv[2], w, h, atoi(argv[5]), atoi(argv[6]), atoi(argv[7]), err, sizeof err);
    if (!m) {
        printf("open failed: %s\n", err);
        return 1;
    }
    auto since = [&] { return std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t0).count(); };
    std::vector<unsigned char> in(size_t(w) * h * 4, 128);
    for (size_t i = 0; i < in.size(); i++) in[i] = (unsigned char)((i * 31 + i / 977) & 255);
    if (argc > 10)
        if (FILE* f = fopen(argv[10], "rb")) {
            if (fread(in.data(), 1, in.size(), f) != in.size()) printf("short input\n");
            fclose(f);
        }
    std::vector<float> out(size_t(w) * h);
    float ms = 0;
    int r = fpd_run(m, in.data(), out.data(), &ms);
    printf("%s, open + first run %.0f ms (first run %.1f), result %d\n", fpd_device(m), since(), ms, r);
    std::vector<float> all;
    for (int i = 0; i < runs && r == 0; i++) {
        auto start = std::chrono::steady_clock::now();
        r = fpd_run(m, in.data(), out.data(), &ms);
        all.push_back(ms);
        if (every) std::this_thread::sleep_until(start + std::chrono::milliseconds(every));
    }
    if (!all.empty()) {
        std::sort(all.begin(), all.end());
        float parts[64];
        int n = fpd_parts(m, parts, 64);
        printf("%dx%d slices %s: median %.1f ms, 95%% %.1f, max %.1f; parts", w, h, argv[7], all[all.size() / 2],
               all[all.size() * 95 / 100], all.back());
        for (int i = 0; i < n; i++) printf(" %.1f", parts[i]);
        printf("\n");
    }
    auto mm = std::minmax_element(out.begin(), out.end());
    printf("depth %.4f to %.4f\n", *mm.first, *mm.second);
    if (argc > 11)
        if (FILE* f = fopen(argv[11], "wb")) {
            fwrite(out.data(), 4, out.size(), f);
            fclose(f);
        }
    fpd_close(m);
    return r;
}
