#include "upsample.h"
#include "band_frame.h"
#include <math.h>
#include "mem_io.h"

#if defined(__SSE4_1__)
#include <immintrin.h>

static inline __m128 noise4(__m128i v)
{
    __m128i bits = _mm_and_si128(_mm_srli_epi32(v, 16), _mm_set1_epi32(0x7fff));
    __m128i centered = _mm_sub_epi32(bits, _mm_set1_epi32(16384));
    return _mm_mul_ps(_mm_cvtepi32_ps(centered), _mm_set1_ps(0x1p-14f));
}
#endif

void dsx_input_decode(uint8_t *mem, int c)
{
    int n = (int)dsx_ru32(mem, c + 18908);
    int pst = c + 19304;
    int ch, j;
    /* Deinterleave T(s)=a*s+b modulo 2^32 into odd/even subsequences.
     * T^2(s)=a^2*s+(a+1)*b advances one stereo frame without changing
     * the last state or the assignment of samples to channels. */
    const uint32_t a = 1103515245u, b = 12345u;
#if defined(__SSE4_1__)
    /* Compose affine maps modulo 2^32. Seed four stereo frames with
     * T^(1,3,5,7) and T^(2,4,6,8); T^8 then advances all lanes at once. */
    const uint32_t a2 = a * a, b2 = (a + 1) * b;
    const uint32_t a4 = a2 * a2, b4 = (a2 + 1) * b2;
    const uint32_t a8 = a4 * a4, b8 = (a4 + 1) * b4;
    __m128i seed = _mm_set1_epi32(dsx_ru32(mem, pst));
    __m128i mul = _mm_setr_epi32(a, a2 * a, a4 * a, a4 * a2 * a);
    __m128i inc = _mm_setr_epi32(b, a2 * b + b2, a4 * b + b4, a4 * (a2 * b + b2) + b4);
    __m128i left = _mm_add_epi32(_mm_mullo_epi32(seed, mul), inc);
    __m128i right = _mm_add_epi32(_mm_mullo_epi32(left, _mm_set1_epi32(a)), _mm_set1_epi32(b));
    float *dst = dsx_pf(mem, c + 0x4d0 + 8 * n);
    for (int step = 0; step < 32; step += 4) {
        if (step) {
            left = _mm_add_epi32(_mm_mullo_epi32(left, _mm_set1_epi32(a8)), _mm_set1_epi32(b8));
            right = _mm_add_epi32(_mm_mullo_epi32(right, _mm_set1_epi32(a8)), _mm_set1_epi32(b8));
        }
        _mm_storeu_ps(dst + step, noise4(left));
        _mm_storeu_ps(dst + DSX_SLOT / 4 + step, noise4(right));
    }
    dsx_wu32(mem, pst, (uint32_t)_mm_extract_epi32(right, 3));
#else
    uint32_t left = a * dsx_ru32(mem, pst) + b, right = a * left + b;
    for (int step = 0; step < 32; step++) {
        int off = c + 0x4d0 + 4 * (2 * n + step);
        if (step) {
            left = (a * a) * left + (a + 1u) * b;
            right = (a * a) * right + (a + 1u) * b;
        }
        int l = (int)((left >> 16) & 0x7fffu) - 16384;
        int r = (int)((right >> 16) & 0x7fffu) - 16384;
        dsx_wf32(mem, off, l * 0x1p-14f);
        dsx_wf32(mem, off + DSX_SLOT, r * 0x1p-14f);
    }
    dsx_wu32(mem, pst, right);
#endif
    for (ch = 0; ch < 2; ch++) {
        int f7 = c + 0x560 + ch * DSX_SLOT;
        float e, thr, v16, base_g;
        double lg;
        dsx_copy_f(dsx_pf(mem, f7 - 144), dsx_pf(mem, f7), 2 * n);
        dsx_copy_f(dsx_pf(mem, f7), dsx_pf(mem, f7 - 16), 2 * n);
        e = dsx_rf32(mem, f7 - 388);
        lg = e > 0.f ? log10((double)e) : -30.0;
        v16 = (float)lg * 10.f;
        base_g = e > 1.0e-12f ? dsx_rf32(mem, c + 19308) : 0.f;
        thr = dsx_rf32(mem, c + 19012);
        if (-110.0 - (double)thr <= (double)v16) {
            if (-80.0 - (double)thr > (double)v16) {
                double ex = ((double)v16 + ((double)thr + 80.0)) / 20.0;
                base_g = (float)pow(10.0, ex) * base_g;
            }
        } else {
            base_g = 0.f;
        }
        {
            float *cur = dsx_pf(mem, f7 - 144);
            int count = 2 * n + 32;
            for (j = 0; j < count; j++)
                cur[j] = (float)((double)cur[j] * (double)base_g);
        }
    }
}
