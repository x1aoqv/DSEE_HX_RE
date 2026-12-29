#include "band_frame.h"
#include "mem_io.h"
#if defined(__AVX__) && defined(__FMA__)
#include <immintrin.h>
#endif

void dsx_synth_fir22(uint8_t *mem, uint32_t coef, uint32_t meta_off, uint32_t src,
                     uint32_t dst)
{
    float *taps = dsx_F(mem, coef);
    /* meta: +0 → mix matrix (shared), +4 → channel count in matrix. */
    float *mix = dsx_F(mem, *(uint32_t *)(mem + meta_off));
    int nch = (int)*(uint32_t *)(mem + meta_off + 4);
    int pos = 20;

#if defined(__AVX__) && defined(__FMA__)
    /* Eight adjacent outputs are independent only when writes cannot
     * change the input window, the 42 taps or the mix matrix. */
    uint32_t mat = *(uint32_t *)(mem + meta_off);
    if (nch == 4 && (dst + 512 <= src || src + 672 <= dst) &&
        (dst + 512 <= coef || coef + 168 <= dst) &&
        (dst + 512 <= mat || mat + 64 <= dst)) {
        __m256 ml = _mm256_loadu_ps(mix), mh = _mm256_loadu_ps(mix + 8);
        /* The mix is 8-periodic. Four groups share the broadcasts but
         * each output keeps its own two ordered chains of twenty FMAs. */
        for (int i = 0; i < 128; i += 32) {
            const float *x = dsx_F(mem, src) + 20 + i;
            __m256 lo[4], hi[4];
            for (int k = 0; k < 4; k++) {
                __m256 center = _mm256_loadu_ps(x + 8 * k);
                lo[k] = _mm256_mul_ps(center, _mm256_set1_ps(taps[0]));
                hi[k] = _mm256_mul_ps(center, _mm256_set1_ps(taps[1]));
            }
            for (int t = 1; t <= 20; t++) {
                __m256 a = _mm256_set1_ps(taps[2 * t]);
                __m256 b = _mm256_set1_ps(taps[2 * t + 1]);
                for (int k = 0; k < 4; k++) {
                    const float *p = x + 8 * k;
                    __m256 l = _mm256_loadu_ps(p - t), r = _mm256_loadu_ps(p + t);
                    __m256 pair = (t == 1 || t == 11) ? _mm256_add_ps(l, r) : _mm256_add_ps(r, l);
                    lo[k] = _mm256_fmadd_ps(a, pair, lo[k]);
                    hi[k] = _mm256_fmadd_ps(b, pair, hi[k]);
                }
            }
            for (int k = 0; k < 4; k++)
                _mm256_storeu_ps(dsx_F(mem, dst) + i + 8 * k,
                    _mm256_add_ps(_mm256_mul_ps(mh, hi[k]), _mm256_mul_ps(ml, lo[k])));
        }
        return;
    }
#endif
    for (;;) {
        float *x = dsx_F(mem, src + 4 * pos);
        int lane;
        for (lane = 0; lane < 2 * nch; lane++) {
            float acc_lo = x87_mul(x[0], taps[0]);
            float acc_hi = x87_mul(x[0], taps[1]);
            for (int t = 1; t <= 20; t++) {
                float pair = symmetric_pair(x, t);
                acc_lo = x87_mac(acc_lo, taps[2 * t], pair);
                acc_hi = x87_mac(acc_hi, taps[2 * t + 1], pair);
            }
            dsx_F(mem, dst + 4 * pos - 80)[lane] = x87_add(
                x87_mul(mix[lane + 2 * nch], acc_hi), x87_mul(mix[lane], acc_lo));
            x += 1;
        }
        if (pos + 2 * nch >= 148)
            break;
        pos += 2 * nch;
    }
}
