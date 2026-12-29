#include "band_frame.h"
#include "mem_io.h"
#if defined(__AVX__) && defined(__FMA__)
#include <immintrin.h>
#endif

void dsx_energy_tap22(uint8_t *mem, uint32_t coef, uint32_t buf, uint32_t out,
                      int nout)
{
    float *c = dsx_F(mem, coef);
    const float *b = dsx_F(mem, buf) + 20;
#if defined(__AVX__) && defined(__FMA__)
    /* Eight independent decimation positions, four bands per register.
     * Keep each tap chain and the energy reduction in original order. */
    __m128 energy = _mm_setzero_ps();
    float es = 0.f;
    for (int r = 0; r < 16; r += 8) {
        __m128 a[8];
        for (int i = 0; i < 8; i++)
            a[i] = _mm_mul_ps(_mm_loadu_ps(c), _mm_set1_ps(b[8 * (r + i)]));
        for (int t = 1; t <= 20; t++) {
            __m128 taps = _mm_loadu_ps(c + 4 * t);
            for (int i = 0; i < 8; i++) {
                float pair = symmetric_pair(b + 8 * (r + i), t);
                a[i] = _mm_fmadd_ps(taps, _mm_set1_ps(pair), a[i]);
            }
        }
        for (int i = 0; i < 8; i++) {
            energy = _mm_fmadd_ps(a[i], a[i], energy);
            if (nout > 4) {
                float v[4];
                _mm_storeu_ps(v, a[i]);
                float sum = ((v[0] + v[1]) + v[2]) + v[3];
                es = x87_sqadd(es, sum);
            }
        }
    }
    _mm_storeu_ps(dsx_F(mem, out), _mm_mul_ps(energy, _mm_set1_ps(0.5f)));
#else
    float e0 = 0.f, e1 = 0.f, e2 = 0.f, e3 = 0.f, es = 0.f;
    /* Four decimated positions share the same 4-band filter bank.
     * Interleave their independent MACs; reduce energies in time order. */
    for (int r = 0; r < 16; r += 4) {
        float a[4][4];
        for (int i = 0; i < 4; i++) {
            float v = b[8 * (r + i)];
            a[i][0] = x87_mul(c[0], v);
            a[i][1] = x87_mul(c[1], v);
            a[i][2] = x87_mul(c[2], v);
            a[i][3] = x87_mul(v, c[3]);
        }
        for (int t = 1; t <= 20; t++) {
            for (int i = 0; i < 4; i++) {
                float pair = symmetric_pair(b + 8 * (r + i), t);
                x87_mac4(&a[i][0], &a[i][1], &a[i][2], &a[i][3], c + 4 * t, pair);
            }
        }
        for (int i = 0; i < 4; i++) {
            e0 = x87_sqadd(e0, a[i][0]);
            e1 = x87_sqadd(e1, a[i][1]);
            e2 = x87_sqadd(e2, a[i][2]);
            e3 = x87_sqadd(e3, a[i][3]);
            if (nout > 4) {
                float sum = x87_add(x87_add(x87_add(a[i][0], a[i][1]), a[i][2]), a[i][3]);
                es = x87_sqadd(es, sum);
            }
        }
    }
    dsx_F(mem, out)[0] = x87_mul(e0, 0.5f);
    dsx_F(mem, out)[1] = x87_mul(e1, 0.5f);
    dsx_F(mem, out)[2] = x87_mul(e2, 0.5f);
    dsx_F(mem, out)[3] = x87_mul(e3, 0.5f);
#endif
    if (nout > 4)
        dsx_F(mem, out)[4] = x87_mul(es, 0.5f);
}
