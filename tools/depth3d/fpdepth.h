#pragma once
#ifdef __cplusplus
extern "C" {
#endif
typedef struct fpd_model fpd_model;
// NULL with the reason in err on failure.
__attribute__((visibility("default"))) fpd_model* fpd_open(const char* param, const char* bin, int w, int h, int gpu, int threads, int slices,
                    char* err, int err_len);
__attribute__((visibility("default"))) int fpd_on_gpu(const fpd_model* m);
__attribute__((visibility("default"))) const char* fpd_device(const fpd_model* m);
// w x h RGBA8 in, w x h floats out (larger is nearer); 0 when done.
__attribute__((visibility("default"))) int fpd_run(fpd_model* m, const unsigned char* rgba, float* out, float* ms);
// How long each slice of the last run took.
__attribute__((visibility("default"))) int fpd_parts(const fpd_model* m, float* ms, int max);
__attribute__((visibility("default"))) void fpd_close(fpd_model* m);
#ifdef __cplusplus
}
#endif
