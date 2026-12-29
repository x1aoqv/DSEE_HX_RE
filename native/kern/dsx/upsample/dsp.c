#include "biquad_df1.h"

#include <math.h>
#include <stdint.h>

#if defined(__AVX__) && defined(__FMA__)
#include <immintrin.h>
#define DSEE_UP_AVX 1
#else
#define DSEE_UP_AVX 0
#endif

#define EXPORT __declspec(dllexport)

/* Low branch: enumerate the same |p-S*u| groups in increasing order.
 * p=0 and S/2 have symmetric pairs; the other phases pair adjacent
 * coefficients. Preserve the f32 rounding after each group, not each tap. */
static void up_low(const float *h, int N, int S, const float *x, float *y,
                   int accumulate, int niter)
{
    for (int t = 0; t < niter; t++) {
        const float *z = x + N + t;
        for (int p = 0; p < S; p++) {
            float acc = 0.f;
            if (p == 0) {
                acc = h[0] * z[0];
                for (int q = 1; q <= N; q++)
                    acc = (float)(((double)z[-q] + z[q]) * h[S * q] + acc);
            } else {
                for (int q = 0; q < N; q++) {
                    int a = S * q + p, b = S * (q + 1) - p;
                    double term;
                    if (a == b)
                        term = ((double)z[-q] + z[q + 1]) * h[a];
                    else if (a < b)
                        term = (double)h[a] * z[-q] + (double)h[b] * z[q + 1];
                    else
                        term = (double)h[b] * z[q + 1] + (double)h[a] * z[-q];
                    acc = (float)(q == 0 ? term : term + acc);
                }
            }
            float scaled = (float)S * acc;
            int i = t * S + p;
            y[i] = accumulate ? y[i] + scaled : scaled;
        }
    }
}

#if DSEE_UP_AVX
/* Independent time positions, not a horizontal sum. Widen before
 * the pair operations and narrow after EVERY group, exactly as in up_low. */
static inline __m256d load4d(const float *p)
{
    return _mm256_cvtps_pd(_mm_loadu_ps(p));
}

static inline void up_low4(const float *h, int N, int S, const float *x,
                           float *y, int accumulate)
{
    /* Eight independent chains: four groups at 2x, two groups at 4x.
     * Interleave positions to hide conversion latency, never taps. */
    /* Only (S,N) = (2,16) or (4,12). Each f32 -> f64 widening is exact.
     * Windows overlap: expand once per hop, not once per phase group.
     * Keep the original f32 center multiply and every intermediate cast. */
    double wide[128 + 2 * 16], taps[4 * 12 + 1];
    for (int i = 0; i < N * S; i += 4)
        _mm256_storeu_pd(taps + i, load4d(h + i));
    taps[N * S] = h[N * S];
    for (int i = 0; i < 128 + 2 * N; i += 4)
        _mm256_storeu_pd(wide + i, load4d(x + i));
    const int groups = 8 / S;
    for (int t = 0; t < 128; t += 4 * groups) {
        const float *z = x + N + t;
        __m128 phase[8];
        for (int k = 0; k < groups; k++) {
            phase[k * S] = _mm_mul_ps(_mm_set1_ps(h[0]), _mm_loadu_ps(z + 4 * k));
        }
        for (int q = 0; q < N; q++) {
            const double *hq = taps + S * q;
            __m256d outer = _mm256_set1_pd(hq[S]), middle = _mm256_set1_pd(hq[S / 2]);
            for (int k = 0; k < groups; k++) {
                const double *p = wide + N + t + 4 * k;
                __m128 *v = phase + k * S;
                __m256d l = _mm256_loadu_pd(p - q), r = _mm256_loadu_pd(p + q + 1);
                __m256d next = _mm256_loadu_pd(p - q - 1);
                __m256d e = _mm256_mul_pd(_mm256_add_pd(next, r), outer);
                __m256d m = _mm256_mul_pd(_mm256_add_pd(l, r), middle);
                v[0] = _mm256_cvtpd_ps(_mm256_add_pd(e, _mm256_cvtps_pd(v[0])));
                if (q)
                    m = _mm256_add_pd(m, _mm256_cvtps_pd(v[S / 2]));
                v[S / 2] = _mm256_cvtpd_ps(m);
                if (S == 4) {
                    __m256d a = _mm256_set1_pd(hq[1]), b = _mm256_set1_pd(hq[3]);
                    __m256d p1 = _mm256_add_pd(_mm256_mul_pd(a, l), _mm256_mul_pd(b, r));
                    __m256d p3 = _mm256_add_pd(_mm256_mul_pd(a, r), _mm256_mul_pd(b, l));
                    if (q) {
                        p1 = _mm256_add_pd(p1, _mm256_cvtps_pd(v[1]));
                        p3 = _mm256_add_pd(p3, _mm256_cvtps_pd(v[3]));
                    }
                    v[1] = _mm256_cvtpd_ps(p1);
                    v[3] = _mm256_cvtpd_ps(p3);
                }
            }
        }
        for (int k = 0; k < groups; k++) {
            __m128 *v = phase + k * S;
            if (S == 2) {
                __m128 lo = _mm_unpacklo_ps(v[0], v[1]);
                v[1] = _mm_unpackhi_ps(v[0], v[1]);
                v[0] = lo;
            } else {
                _MM_TRANSPOSE4_PS(v[0], v[1], v[2], v[3]);
            }
        }
        for (int j = 0; j < 8; j++) {
            float *dst = y + t * S + j * 4;
            __m128 scaled = _mm_mul_ps(_mm_set1_ps((float)S), phase[j]);
            if (accumulate)
                scaled = _mm_add_ps(_mm_loadu_ps(dst), scaled);
            _mm_storeu_ps(dst, scaled);
        }
    }
}

static inline int disjoint(const float *a, int na, const float *b, int nb)
{
    return (uintptr_t)(a + na) <= (uintptr_t)b || (uintptr_t)(b + nb) <= (uintptr_t)a;
}

/* h[end], h[end-1], ..., h[end-7] without AVX2 or out-of-bounds loads. */
static inline __m256 reverse8(const float *end)
{
    __m256 v = _mm256_permute_ps(_mm256_loadu_ps(end - 7), 0x1b);
    return _mm256_permute2f128_ps(v, v, 0x01);
}

/* Four independent time positions share the same forward/reverse phases.
 * Keep the alternating MAC order within each lane and the phase-zero tail. */
static inline void up_high4(const float *h, int N, int S, const float *x,
                            float *y, int accumulate)
{
    for (int t = 0; t < 32; t += 4) {
        const float *z = x + N + t;
        for (int r = 0; r < S; r += 8) {
            __m256 acc[4];
            __m256 first = _mm256_loadu_ps(h + r);
            __m256 second = reverse8(h + S - r);
            for (int i = 0; i < 4; i++) {
                acc[i] = _mm256_mul_ps(first, _mm256_set1_ps(z[i]));
                acc[i] = _mm256_fmadd_ps(second, _mm256_set1_ps(z[i + 1]), acc[i]);
            }
            for (int q = 1; q < N; q++) {
                __m256 a = _mm256_loadu_ps(h + S * q + r);
                __m256 b = reverse8(h + S * (q + 1) - r);
                for (int i = 0; i < 4; i++) {
                    acc[i] = _mm256_fmadd_ps(a, _mm256_set1_ps(z[i - q]), acc[i]);
                    acc[i] = _mm256_fmadd_ps(b, _mm256_set1_ps(z[i + 1 + q]), acc[i]);
                }
            }
            for (int i = 0; i < 4; i++) {
                if (r == 0) {
                    __m128 lo = _mm256_castps256_ps128(acc[i]);
                    lo = _mm_fmadd_ss(_mm_set_ss(h[S * N]), _mm_set_ss(z[i - N]), lo);
                    acc[i] = _mm256_blend_ps(acc[i], _mm256_castps128_ps256(lo), 1);
                }
                float *dst = y + (t + i) * S + r;
                __m256 v = _mm256_mul_ps(acc[i], _mm256_set1_ps((float)S));
                if (accumulate)
                    v = _mm256_add_ps(_mm256_loadu_ps(dst), v);
                _mm256_storeu_ps(dst, v);
            }
        }
    }
}
#endif

/* High branch: each phase retains its own multiply, then alternating
 * right/left fused MACs in the original order. Only phase 0 has a tail. */
static void up_high(const float *h, int N, int S, const float *x, float *y,
                    int accumulate, int niter)
{
    float Sf = (float)S;
    int t, r, q;
    for (t = 0; t < niter; t++) {
        int k = N + t;
        float acc[16];
        float xa = x[k];
        float xb = x[k + 1];
#if DSEE_UP_AVX
        if (S == 8 || S == 16) {
            for (r = 0; r < S; r += 8) {
                __m256 a = _mm256_mul_ps(_mm256_loadu_ps(h + r), _mm256_set1_ps(xa));
                a = _mm256_fmadd_ps(reverse8(h + S - r), _mm256_set1_ps(xb), a);
                for (q = 1; q < N; q++) {
                    const float *hq = h + S * q;
                    a = _mm256_fmadd_ps(_mm256_loadu_ps(hq + r),
                                        _mm256_set1_ps(x[k - q]), a);
                    a = _mm256_fmadd_ps(reverse8(hq + S - r),
                                        _mm256_set1_ps(x[k + 1 + q]), a);
                }
                _mm256_storeu_ps(acc + r, a);
            }
            acc[0] = fmaf(h[S * N], x[k - N], acc[0]);
            {
                __m256 vs = _mm256_set1_ps(Sf);
                for (r = 0; r < S; r += 8) {
                    __m256 sc = _mm256_mul_ps(_mm256_loadu_ps(acc + r), vs);
                    if (accumulate) {
                        __m256 yy = _mm256_loadu_ps(y + t * S + r);
                        sc = _mm256_add_ps(yy, sc);
                    }
                    _mm256_storeu_ps(y + t * S + r, sc);
                }
            }
            continue;
        }
#endif
        for (r = 0; r < S; r++)
            acc[r] = h[r] * xa;
        for (r = S - 1; r >= 0; r--)
            acc[r] = fmaf(h[S - r], xb, acc[r]);
        for (q = 1; q < N; q++) {
            float aq = x[k - q];
            float bq = x[k + 1 + q];
            for (r = 0; r < S; r++)
                acc[r] = fmaf(h[S * q + r], aq, acc[r]);
            for (r = S - 1; r >= 0; r--)
                acc[r] = fmaf(h[S * q + S - r], bq, acc[r]);
        }
        acc[0] = fmaf(h[S * N], x[k - N], acc[0]);
        for (r = 0; r < S; r++) {
            int i = t * S + r;
            float scaled = Sf * acc[r];
            y[i] = accumulate ? (y[i] + scaled) : scaled;
        }
    }
}

EXPORT void dsee_upsample(const float *h, int N, int S, const float *x,
                          float *y, int accumulate, int niter)
{
    if (S != 2 && S != 4 && S != 8 && S != 16)
        return;
    if (niter <= 0)
        niter = (S <= 4) ? 128 : 32;
#if DSEE_UP_AVX
    if (niter == 32 && ((S == 8 && (N == 14 || N == 2)) || (S == 16 && (N == 12 || N == 2))) &&
        disjoint(x, niter + 2 * N, y, niter * S) && disjoint(h, N * S + 1, y, niter * S)) {
        if (S == 8)
            up_high4(h, N, 8, x, y, accumulate);
        else
            up_high4(h, N, 16, x, y, accumulate);
        return;
    }
    if (niter == 128 && ((S == 2 && N == 16) || (S == 4 && N == 12)) &&
        disjoint(x, niter + 2 * N, y, niter * S) && disjoint(h, N * S + 1, y, niter * S)) {
        if (S == 2)
            up_low4(h, 16, 2, x, y, accumulate);
        else
            up_low4(h, 12, 4, x, y, accumulate);
        return;
    }
#endif
    if (S > 4)
        up_high(h, N, S, x, y, accumulate, niter);
    else
        up_low(h, N, S, x, y, accumulate, niter);
}

EXPORT void dsee_biquad(const float *coef, float gain, float *buf,
                        const float *src, float *st, int n)
{
    dsee_biquad_apply_gain(buf, src, gain, n);
    dsee_biquad_df1_section(buf, n, coef, st);
}

#if DSEE_UP_AVX
/* Stride-4 decimator. Transpose the input into four residue classes;
 * tap j for output k reads phase[j % 4][k + j / 4]. The last sample
 * accessed is 4*31+20 = 144, not the end of a padded SIMD block. */
static void fir21_decimate4(const float *c, const float *in, float *out)
{
    float phase[4][37];
    for (int k = 0; k < 36; k += 4) {
        __m128 a = _mm_loadu_ps(in + 4 * k), b = _mm_loadu_ps(in + 4 * k + 4);
        __m128 d = _mm_loadu_ps(in + 4 * k + 8), e = _mm_loadu_ps(in + 4 * k + 12);
        _MM_TRANSPOSE4_PS(a, b, d, e);
        _mm_storeu_ps(phase[0] + k, a);
        _mm_storeu_ps(phase[1] + k, b);
        _mm_storeu_ps(phase[2] + k, d);
        _mm_storeu_ps(phase[3] + k, e);
    }
    phase[0][36] = in[144];
    for (int k = 0; k < 32; k += 16) {
        __m128 acc[4];
        for (int g = 0; g < 4; g++)
            acc[g] = _mm_mul_ps(_mm_set1_ps(c[0]), _mm_loadu_ps(phase[2] + k + 4 * g + 2));
        for (int t = 1; t <= 10; t++) {
            const float *l = phase[(10 - t) % 4] + k + (10 - t) / 4;
            const float *r = phase[(10 + t) % 4] + k + (10 + t) / 4;
            __m256d coef = _mm256_set1_pd(c[t]);
            for (int g = 0; g < 4; g++) {
                __m256d a = _mm256_cvtps_pd(_mm_loadu_ps(l + 4 * g));
                __m256d b = _mm256_cvtps_pd(_mm_loadu_ps(r + 4 * g));
                /* Do not contract: the widened pair need not fit f32. */
                __m256d product = _mm256_mul_pd(_mm256_add_pd(a, b), coef);
                acc[g] = _mm256_cvtpd_ps(_mm256_add_pd(product, _mm256_cvtps_pd(acc[g])));
            }
        }
        for (int g = 0; g < 4; g++)
            _mm_storeu_ps(out + k + 4 * g, acc[g]);
    }
}
#endif

EXPORT void dsee_fir21(const float *c, int stride, const float *in, float *out)
{
    int n, k, t;
#if DSEE_UP_AVX
    if (stride == 4 && disjoint(in, 145, out, 32) && disjoint(c, 11, out, 32)) {
        fir21_decimate4(c, in, out);
        return;
    }
#endif
    if (stride <= 0)
        stride = 1;
    n = 128 / stride;
    for (k = 0; k < n; k++) {
        int r = k * stride + 10;
        float acc = c[0] * in[r];
        for (t = 1; t < 11; t++) {
            double term = ((double)in[r - t] + (double)in[r + t]) * (double)c[t] +
                          (double)acc;
            acc = (float)term;
        }
        out[k] = acc;
    }
}
