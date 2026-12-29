#include "upsample.h"
#if defined(__AVX__) && defined(__FMA__)
#include <immintrin.h>

/* Four bands for four decimated positions at once. Each double product
 * is exact (two f32 operands); keep the store to f32 after every add.
 * Do not sum energies in parallel across time: that changes rounding. */
static void energy_bands(const float *c, const float *buf, float *out)
{
    __m128 e = _mm_setzero_ps();
    for (int r = 0; r < 16; r += 4) {
        const float *center = buf + 10 + r * 8;
        __m128 a[4];
        for (int i = 0; i < 4; i++)
            a[i] = _mm_mul_ps(_mm_loadu_ps(c), _mm_set1_ps(center[i * 8]));
        for (int j = 1; j <= 10; j++) {
            __m256d taps = _mm256_cvtps_pd(_mm_loadu_ps(c + 4 * j));
            for (int i = 0; i < 4; i++) {
                const float *x = center + i * 8;
                float pair = (float)((double)x[-j] + x[j]);
                a[i] = _mm256_cvtpd_ps(_mm256_fmadd_pd(
                    taps, _mm256_set1_pd(pair), _mm256_cvtps_pd(a[i])));
            }
        }
        for (int i = 0; i < 4; i++) {
            __m256d v = _mm256_cvtps_pd(a[i]);
            e = _mm256_cvtpd_ps(_mm256_fmadd_pd(v, v, _mm256_cvtps_pd(e)));
        }
    }
    _mm_storeu_ps(out, e);
}
#endif

void dsx_energy4(const float *c, const float *buf, float *out)
{
    int v3 = 12;
    int round, j;
    float e0 = 0.f, e1 = 0.f, e2 = 0.f, e3 = 0.f, es = 0.f;
    for (round = 0; round < 16; round++) {
        float s = buf[v3 - 2];
        float a0 = (float)((double)c[0] * (double)s);
        float a1 = (float)((double)c[1] * (double)s);
        float a2 = (float)((double)c[2] * (double)s);
        float a3 = (float)((double)c[3] * (double)s);
        for (j = 1; j < 11; j++) {
            s = (float)((double)buf[v3 - 2 - j] + (double)buf[v3 + j - 2]);
            a0 = (float)((double)c[4 * j + 0] * (double)s + (double)a0);
            a1 = (float)((double)c[4 * j + 1] * (double)s + (double)a1);
            a2 = (float)((double)c[4 * j + 2] * (double)s + (double)a2);
            a3 = (float)((double)c[4 * j + 3] * (double)s + (double)a3);
        }
        e0 = (float)((double)a0 * (double)a0 + (double)e0);
        e1 = (float)((double)a1 * (double)a1 + (double)e1);
        e2 = (float)((double)a2 * (double)a2 + (double)e2);
        e3 = (float)((double)a3 * (double)a3 + (double)e3);
        {
            float tf = (float)((double)a0 + (double)a1 + (double)a2 + (double)a3);
            es = (float)((double)tf * (double)tf + (double)es);
        }
        v3 += 8;
    }
    out[0] = e0;
    out[1] = e1;
    out[2] = e2;
    out[3] = e3;
    out[4] = es;
}

void dsx_energy_f80(const float *c, const float *buf, float *out)
{
#if defined(__AVX__) && defined(__FMA__)
    /* energy16 immediately replaces out[4]. Omit the unused sum-of-bands
     * energy only if its store cannot affect energy16's input. */
    if ((uintptr_t)(out + 4) < (uintptr_t)(buf + 20) ||
        (uintptr_t)(out + 4) >= (uintptr_t)(buf + 148))
        energy_bands(c, buf, out);
    else
#endif
        dsx_energy4(c, buf, out);
    dsx_energy16(buf + 20, out + 4);
}
