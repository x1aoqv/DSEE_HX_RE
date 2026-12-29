#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef __AVX__
#include <immintrin.h>
#endif

#ifdef _WIN32
#include <windows.h>
static double dsee_now(void)
{
    static LARGE_INTEGER freq;
    LARGE_INTEGER t;
    if (!freq.QuadPart)
        QueryPerformanceFrequency(&freq);
    QueryPerformanceCounter(&t);
    return (double)t.QuadPart / (double)freq.QuadPart;
}
#else
#include <time.h>
static double dsee_now(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + (double)ts.tv_nsec * 1e-9;
}
#endif

#include "dsx.h"
#include "dsx_layout.h"
#include "mem_io.h"

#define EXPORT __declspec(dllexport)

void dsee_heq(float *ring0, float *ring1, float *hist0, float *hist1, int *lag,
              int *hidx, const int *delay, double gain, const int32_t *in,
              int32_t *out, int nframe);
void dsee_frame(uint8_t *mem, const int32_t *in, int n_in, int n_out,
                int n_in_ch, int n_out_ch, float *pcm);

/* The file sink consumes the integer directly. The float API converts
 * it back exactly, so re-packing that float would give the same integer. */
static void dsee_quant_frame(float *frame, int n, int32_t *q31)
{
    const float hi = 0x1.fffffep-1f;
    int i = 0;
#ifdef __AVX__
    /* The clamped f32 times 2^31 is exact. Truncation removes bits,
     * so the integer still needs at most 24 significant bits. Both the
     * conversion back and the power-of-two scaling are therefore exact.
     * Go through integer zero even for -0 and tiny negative samples. */
    for (; i + 8 <= n; i += 8) {
        __m256 v = _mm256_loadu_ps(frame + i);
        if (_mm256_movemask_ps(_mm256_cmp_ps(v, v, _CMP_UNORD_Q)))
            break;
        v = _mm256_min_ps(_mm256_set1_ps(hi), v);
        v = _mm256_max_ps(_mm256_set1_ps(-1.f), v);
        __m256i iv = _mm256_cvttps_epi32(_mm256_mul_ps(v, _mm256_set1_ps(0x1p31f)));
        if (q31)
            _mm256_storeu_si256((__m256i *)(q31 + i), iv);
        else
            _mm256_storeu_ps(frame + i,
                _mm256_mul_ps(_mm256_cvtepi32_ps(iv), _mm256_set1_ps(0x1p-31f)));
    }
#endif
    for (; i < n; i++) {
        float v = frame[i];
        int iv;
        if (v >= hi)
            iv = 2147483520;
        else if (v <= -1.f)
            iv = -2147483647 - 1;
        else
            iv = (int)((double)v * 2147483648.0);
        if (q31)
            q31[i] = iv;
        else
            frame[i] = (float)((double)iv / 2147483648.0);
    }
}

static void heq_i32_to_f32(const int32_t *heq, float *frame, int n_in, int n_out)
{
    int i;
    for (i = n_in; i < n_out; i++)
        frame[i] = 0.f;
    /* Rounding i32 to f32 commutes with this exact exponent shift:
     * every nonzero scaled input is normal, even after rounding. */
    for (i = 0; i < n_in; i++)
        frame[i] = (float)heq[i] * 0x1p-31f;
}

/* 1 = HEQ on (default); 0 = dry pass-through (advanced bypass). */
static int g_heq_enabled = 1;

__declspec(dllexport) void dsee_set_heq_enabled(int enabled)
{
    g_heq_enabled = enabled ? 1 : 0;
}

EXPORT int dsee_heq_enabled(void)
{
    return g_heq_enabled;
}

/* Internal Rust entry point. Exactly one disjoint output slice is live.
 * Q31 output uses one reusable float hop, never a type-punned i32 buffer. */
int dsee_process_blocks(uint8_t *mem, float *ring0, float *ring1,
                        float *hist0, float *hist1, int *lag, int *hidx,
                        const int *delay, double gain, const int32_t *pcm,
                        int hops, int n_in, int n_out, int n_in_ch,
                        int n_out_ch, float *out, int32_t *q31)
{
    float scratch[2 * 512];
    int32_t heq[2 * 512];
    int h;
    if (hops < 0 || n_in < 2 || (n_in & 1) || n_in > 1024 || n_out < n_in ||
        (hops && !out && !q31) || (q31 && (out || n_out > 1024)))
        return 1;
    {
        /* DSEE_PROFILE = hop totals only. F80 sub-timers use F80_DETAIL. */
        int do_prof = getenv("DSEE_PROFILE") != NULL;
        double sec_heq = 0, sec_f76 = 0, sec_f80 = 0, sec_quant = 0, t0;
        int f76_on = (int)dsx_ru32(mem, DSX_OFF_F76_ENABLE);
        int f80_on = (int)dsx_ru32(mem, DSX_OFF_F80_ENABLE);
        int detail = f80_on && getenv("F80_DETAIL") != NULL;
        for (h = 0; h < hops; h++) {
            float *frame = q31 ? scratch : out + (size_t)h * n_out;
            const int32_t *hop_pcm = pcm + (size_t)h * n_in;
            if (do_prof)
                t0 = dsee_now();
            if (g_heq_enabled) {
                dsee_heq(ring0, ring1, hist0, hist1, lag, hidx, delay, gain,
                         hop_pcm, heq, n_in / 2);
                hop_pcm = heq;
            }
            if (do_prof)
                sec_heq += dsee_now() - t0;

            heq_i32_to_f32(hop_pcm, frame, n_in, n_out);

            if (f76_on) {
                if (do_prof)
                    t0 = dsee_now();
                dsee_f76_frame(mem, frame, n_in_ch, n_in_ch, 0);
                if (do_prof)
                    sec_f76 += dsee_now() - t0;
            }
            if (f80_on) {
                if (do_prof)
                    t0 = dsee_now();
                dsx_f80_hop(mem, frame, n_in_ch, n_out_ch, detail);
                if (do_prof)
                    sec_f80 += dsee_now() - t0;
            }

            if (do_prof)
                t0 = dsee_now();
            dsee_quant_frame(frame, n_out, q31 ? q31 + (size_t)h * n_out : NULL);
            if (do_prof)
                sec_quant += dsee_now() - t0;
        }
        if (do_prof) {
            fprintf(stderr,
                    "DSEE_PROFILE hops=%d heq=%.4fs f76=%.4fs%s f80=%.4fs%s "
                    "quant=%.4fs\n",
                    hops, sec_heq, sec_f76, f76_on ? "" : "(off)", sec_f80,
                    f80_on ? "" : "(off)", sec_quant);
            fflush(stderr);
        }
    }
    return 0;
}

EXPORT int dsee_process_i32(uint8_t *mem, float *ring0, float *ring1,
                            float *hist0, float *hist1, int *lag, int *hidx,
                            const int *delay, double gain, const int32_t *pcm,
                            int hops, int n_in, int n_out, int n_in_ch,
                            int n_out_ch, float *out)
{
    return dsee_process_blocks(mem, ring0, ring1, hist0, hist1, lag, hidx, delay,
                               gain, pcm, hops, n_in, n_out, n_in_ch, n_out_ch, out, NULL);
}

EXPORT void dsee_frame(uint8_t *mem, const int32_t *in, int n_in, int n_out,
                       int n_in_ch, int n_out_ch, float *pcm)
{
    heq_i32_to_f32(in, pcm, n_in, n_out);
    dsee_dsp(mem, pcm, n_in_ch, n_out_ch);
    dsee_quant_frame(pcm, n_out, NULL);
}
