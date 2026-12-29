#include "upsample.h"
#include <math.h>
#include <string.h>
#include "mem_io.h"
#if defined(__AVX__) && defined(__FMA__)
#include <immintrin.h>

/* Independent positions share the two tap broadcasts. Products of two
 * widened binary32 values are exact in binary64, so an explicit double
 * FMA preserves every rounding, including the f32 store after each tap. */
static inline __attribute__((always_inline)) void
window_groups(const float *w, const float *mid, float *out0, float *out1,
              int groups, int same, int ntaps)
{
    __m128 a[6], b[6];
    for (int k = 0; k < groups; k++) {
        __m128 center = _mm_loadu_ps(w + 4 * k);
        a[k] = _mm_mul_ps(center, _mm_set1_ps(mid[0]));
        if (!same)
            b[k] = _mm_mul_ps(center, _mm_set1_ps(mid[25]));
    }
    for (int j = 1; j < ntaps; j++) {
        __m256d x = _mm256_set1_pd(mid[j]), y = _mm256_set1_pd(mid[25 + j]);
        for (int k = 0; k < groups; k++) {
            const float *p = w + 4 * k;
            __m256d t = _mm256_cvtps_pd(_mm_add_ps(_mm_loadu_ps(p - j), _mm_loadu_ps(p + j)));
            a[k] = _mm256_cvtpd_ps(_mm256_fmadd_pd(t, x, _mm256_cvtps_pd(a[k])));
            if (!same)
                b[k] = _mm256_cvtpd_ps(_mm256_fmadd_pd(t, y, _mm256_cvtps_pd(b[k])));
        }
    }
    for (int k = 0; k < groups; k++) {
        _mm_storeu_ps(out0 + 4 * k, a[k]);
        _mm_storeu_ps(out1 + 4 * k, same ? a[k] : b[k]);
    }
}

static inline __attribute__((always_inline)) int
window_prefix(const float *win, const float *mid, float *l, float *r,
              int count, int same, int ntaps)
{
    int i = 0;
    /* Fill the same six independent accumulators with positions rather
     * than channels when there is only one filter to evaluate. */
    if (same) {
        for (; i + 24 <= count; i += 24)
            window_groups(win + i + 24, mid, l + i, r + i, 6, 1, ntaps);
    }
    for (; i + 12 <= count; i += 12)
        window_groups(win + i + 24, mid, l + i, r + i, 3, same, ntaps);
    if (i + 8 <= count) {
        window_groups(win + i + 24, mid, l + i, r + i, 2, same, ntaps);
        i += 8;
    }
    return i;
}

/* A zero tap need not preserve -0. With bounded window entries its
 * product is always a signed zero, so only a negative-zero accumulator
 * may need replay. Keep exceptional environments on the full loop. */
enum { SHORT_PREFIX = 108, SHORT_TAPS = 12 };

static int short_window(const float *win, const float *mid)
{
    static const float zero[25 - SHORT_TAPS] = {0};
    if ((_mm_getcsr() & 0xffc0) != 0x1f80 ||
        memcmp(mid + SHORT_TAPS, zero, sizeof zero) ||
        memcmp(mid + 25 + SHORT_TAPS, zero, sizeof zero))
        return 0;
    /* Output i reads win[i..i+48]. Overlap the final vector rather than
     * reading beyond the last SIMD output's window. */
    const int last = SHORT_PREFIX + 48 - 8;
    __m256 fail = _mm256_setzero_ps();
    for (int i = 0; i < SHORT_PREFIX + 48; i += 8) {
        __m256 v = _mm256_loadu_ps(win + (i > last ? last : i));
        __m256 mag = _mm256_andnot_ps(_mm256_set1_ps(-0.f), v);
        fail = _mm256_or_ps(fail, _mm256_cmp_ps(mag, _mm256_set1_ps(1.f), _CMP_NLE_UQ));
    }
    return !_mm256_movemask_ps(fail);
}

/* With win[109..156] = +0, every active pair at position i >= 96
 * reads only +0: i + 24 - 11 >= 109. A positive-sign center tap
 * starts at +0. Adding either sign of zero then preserves +0 in RN.
 * The omitted taps are +0 and the entire window is bounded. */
static int zero_suffix(const float *win, const float *mid)
{
    static const float zero[48] = {0};
    return !signbit(mid[0]) && !signbit(mid[25]) &&
           !memcmp(win + 109, zero, sizeof zero);
}

static int has_negative_zero(const float *v, int count)
{
    __m128i mask = _mm_setzero_si128();
    for (int i = 0; i < count; i += 4) {
        __m128i bits = _mm_castps_si128(_mm_loadu_ps(v + i));
        mask = _mm_or_si128(mask, _mm_cmpeq_epi32(bits, _mm_set1_epi32(INT32_MIN)));
    }
    return _mm_movemask_ps(_mm_castsi128_ps(mask));
}
#endif

void dsx_band_gain_f80(uint8_t *mem, int c)
{
    float *mid = dsx_pf(mem, c + 19100);
    float *taps = dsx_pf(mem, c + 19036);
    float v55[8];
    int ref = (int)dsx_ru32(mem, c + 19300);
    int path = (int)dsx_ru32(mem, c + DSX_OFF_PATH_MODE);
    const float *src = dsx_pf(mem, (int)dsx_ru32(mem, c + 18924));
    const float *win = dsx_pf(mem, (int)dsx_ru32(mem, c + 18928));
    int klen = (int)dsx_ru32(mem, c + 18932);
    int result = klen + 49;
    int outs[2];
    int frame, i, k, ti;
    /* Both channels read the same gain curve and basis. Only share the
     * calculation for identical energy words and a disjoint source table.
     * The two mid arrays remain observable in the context. */
    int energy = c + 4 * (ref + 241);
    int shared = c == DSX_CTX && (unsigned)ref <= 3 &&
                 dsx_ru32(mem, c + 18924) >= DSX_CTX + 19300 &&
                 dsx_ru32(mem, c + 18960) == DSX_CTX + 1392 &&
                 dsx_ru32(mem, c + 18968) == DSX_CTX + 3556 &&
                 !memcmp(mem + energy, mem + energy + DSX_SLOT, 3 * sizeof(float));
    int channels = shared ? 1 : 2;
    memset(mid, 0, 50 * sizeof(float));
    for (frame = 0; frame < channels; frame++) {
        int base = energy + frame * DSX_SLOT;
        float db[3];
        int p = 0;
        for (i = 0; i < 3; i++) {
            float e = dsx_rf32(mem, base + 4 * i);
            double lg = e > 0.f ? log10((double)e) : -30.0;
            float lgf = (float)lg;

            db[i] = lgf * 10.f + 120.f;
        }
        for (k = 0; k < 4; k++) {
            float v = taps[p];
            v = (float)((double)v + (double)taps[p + 1] * (double)db[0]);
            v = (float)((double)v + (double)taps[p + 2] * (double)db[1]);
            v = (float)((double)v + (double)taps[p + 3] * (double)db[2]);
            v55[frame + 2 * k] = (float)pow(10.0, ((double)v - (double)db[2]) / 20.0);
            p += 4;
        }
    }
    for (frame = 0; frame < channels; frame++) {
        float *dst = mid + 25 * frame;
        if (path == DSX_PATH_BYPASS) {
            for (i = 0; i < 25; i++)
                dst[i] = (float)((double)dst[i] + (double)src[i]);
        } else {
            /* Each row is a contiguous 25-tap basis. Narrow after each
             * row, not once after summing the four scaled rows. */
            for (k = 0; k < 4; k++) {
                double g = v55[frame + 2 * k];
                for (i = 0; i < 25; i++)
                    dst[i] = (float)(g * (double)src[25 * k + i] + (double)dst[i]);
            }
        }
    }
    if (shared)
        memcpy(mid + 25, mid, 25 * sizeof(float));
    outs[0] = (int)dsx_ru32(mem, c + 18960);
    outs[1] = (int)dsx_ru32(mem, c + 18968);
    int oi = 0;
#if defined(__AVX__) && defined(__FMA__)
    /* The same window and bit-identical taps imply identical partial
     * sums after every f32 rounding. Only share the original SIMD prefix
     * with disjoint standard outputs; leave the scalar tail unchanged. */
    float *out0 = dsx_pf(mem, outs[0]), *out1 = dsx_pf(mem, outs[1]);
    int count = result - 24;
    int standard = (count == 109 || count == 189) && c == DSX_CTX &&
                   dsx_ru32(mem, c + 18928) >= F80_AUDIO_END &&
                   outs[0] == c + 1392 && outs[1] == c + 3556;
    int same = standard && !memcmp(mid, mid + 25, 25 * sizeof(float));
    int sparse = standard && count == SHORT_PREFIX + 1 && short_window(win, mid);
    if (same || sparse) {
        for (int j = 0; j < (same ? 25 : 50); j++)
            if (!isfinite(mid[j])) {
                same = sparse = 0;
                break;
            }
    }
    if (sparse) {
        int limit = zero_suffix(win, mid) ? 96 : count;
        oi = same ? window_prefix(win, mid, out0, out1, limit, 1, SHORT_TAPS)
                  : window_prefix(win, mid, out0, out1, limit, 0, SHORT_TAPS);
        if (has_negative_zero(out0, oi) || (!same && has_negative_zero(out1, oi))) {
            oi = 0;
        } else if (limit < count) {
            memset(out0 + oi, 0, (count - oi) * sizeof(float));
            memset(out1 + oi, 0, (count - oi) * sizeof(float));
            oi = count;
        }
    }
    if (!oi)
        oi = same ? window_prefix(win, mid, out0, out1, count, 1, 25)
                  : window_prefix(win, mid, out0, out1, count, 0, 25);
#endif
    for (ti = 0; ti < 2; ti++) {
        const float *cv = mid + ti * 25;
        float *out = dsx_pf(mem, outs[ti]);
        for (int iout = oi; iout < result - 24; iout++) {
            int cen = iout + 24;
            float acc = (float)((double)win[cen] * (double)cv[0]);
            int j;
            for (j = 1; j < 25; j++) {
                float t = (float)((double)win[cen - j] + (double)win[cen + j]);
                acc = (float)((double)t * (double)cv[j] + (double)acc);
            }
            out[iout] = acc;
        }
    }
}
