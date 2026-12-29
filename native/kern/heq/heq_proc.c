#include <stdint.h>
#include <string.h>

#define EXPORT __declspec(dllexport)

#define RING 1589

static const double K0 = 0.6484;
static const double K1 = 0.6016;
static const double K2 = 0.5391;

static float heq_flush(double x)
{
    float v = (float)x;
    const float eps = 0x1p-10f;
    if ((double)v > -(double)eps && (double)v < (double)eps)
        return 0.f;
    return v;
}

static void heq_ring_write(float *ring, int idx, float value)
{
    int mirror = idx >= RING ? idx - RING : idx + RING;
    ring[idx] = value;
    ring[mirror] = value;
}

/* One channel through the lattice; L/R share lag/hidx, own ring+hist. */
static int32_t heq_channel(float *ring, float *hist, int lag, int hidx, int s0,
                           int s1, int s2, int s3, int s4, int s5, int dry_at,
                           int32_t sample, double gain)
{
    double xs = (double)sample;
    float x32 = (float)xs;
    double v68, v57, v59, v42, v62, v64, v66;
    float v20, v24, v27, v30, v33, v35;
    float mixed;
    double d;

    hist[hidx] = x32;
    hist[hidx + 21] = x32;

    v68 = ring[s0];
    v20 = heq_flush(xs - v68 * K0);
    heq_ring_write(ring, lag, v20);
    v57 = (float)(v68 + (double)v20 * K0);

    v68 = ring[s1];
    v24 = heq_flush((double)v57 - v68 * K1);
    heq_ring_write(ring, s0, v24);
    v59 = (float)(v68 + (double)v24 * K1);

    v68 = ring[s2];
    v27 = heq_flush((double)v59 - v68 * K2);
    heq_ring_write(ring, s1, v27);
    v42 = (float)(v68 + (double)v27 * K2);

    v68 = ring[s3];
    v30 = heq_flush(v68 * K0 + xs);
    heq_ring_write(ring, s2, v30);
    v62 = (float)(v68 - (double)v30 * K0);

    v68 = ring[s4];
    v33 = heq_flush(v68 * K1 + (double)v62);
    heq_ring_write(ring, s3, v33);
    v64 = (float)(v68 - (double)v33 * K1);

    v68 = ring[s5];
    v35 = heq_flush(v68 * K2 + (double)v64);
    heq_ring_write(ring, s4, v35);
    v66 = (float)(v68 - (double)v35 * K2);

    mixed = (float)(((double)v66 + (double)v42) * gain + (double)hist[dry_at]);
    d = mixed;
    if (d > 2147483647.0)
        return 2147483647;
    if (d < -2147483648.0)
        return (int32_t)(-2147483647 - 1);
    return (int32_t)d;
}

#if defined(__AVX__)
#include <immintrin.h>

/* Lanes run backwards in time so every ring access is contiguous. The
 * smallest table delay is 4 frames (23 in the lattice). A four-frame
 * group cannot read any earlier lane's writes. At wrap points where a
 * lattice store would split, leave the group to the scalar loop. */
static inline void ring4(float *ring, int end, __m128 v)
{
    int mirror = end >= RING ? end - RING : end + RING;
    _mm_storeu_ps(ring + end - 3, v);
    _mm_storeu_ps(ring + mirror - 3, v);
}

static inline __m256d tap4(const float *ring, int end)
{
    return _mm256_cvtps_pd(_mm_loadu_ps(ring + end - 3));
}

static inline __m256d stage4(float *ring, int dst, __m256d old, __m256d x, double k)
{
    __m256d coef = _mm256_set1_pd(k);
    __m128 v = _mm256_cvtpd_ps(_mm256_sub_pd(x, _mm256_mul_pd(old, coef)));
    __m128 mag = _mm_andnot_ps(_mm_set1_ps(-0.f), v);
    v = _mm_andnot_ps(_mm_cmplt_ps(mag, _mm_set1_ps(0x1p-10f)), v);
    ring4(ring, dst, v);
    __m256d next = _mm256_add_pd(old, _mm256_mul_pd(_mm256_cvtps_pd(v), coef));
    return _mm256_cvtps_pd(_mm256_cvtpd_ps(next));
}

/* A descending four-sample write can straddle the 21-frame seam.
 * The middle copy is contiguous; repair only its two outer fragments. */
static inline void history4(float *hist, int pos, __m128 f)
{
    _mm_storeu_ps(hist + pos + 18, f);
    if (pos >= 3) {
        _mm_storeu_ps(hist + pos - 3, f);
    } else {
        switch (pos) {
        case 0:
            memcpy(hist, hist + 21, sizeof(float));
            memcpy(hist + 39, hist + 18, 3 * sizeof(float));
            break;
        case 1:
            memcpy(hist, hist + 21, 2 * sizeof(float));
            memcpy(hist + 40, hist + 19, 2 * sizeof(float));
            break;
        default:
            memcpy(hist, hist + 21, 3 * sizeof(float));
            memcpy(hist + 41, hist + 20, sizeof(float));
        }
    }
}

static inline __m128i channel4(float *ring, int lag,
                               int s0, int s1, int s2, int s3, int s4, int s5,
                               __m256d d, __m128i samples, double gain)
{
    /* The last tap can alias a later lane's mirrored write at 192 kHz. */
    __m256d last = tap4(ring, s5);
    __m256d x = _mm256_cvtepi32_pd(samples);
    __m256d a = stage4(ring, lag, tap4(ring, s0), x, K0);
    a = stage4(ring, s0, tap4(ring, s1), a, K1);
    a = stage4(ring, s1, tap4(ring, s2), a, K2);
    /* Negating k just swaps add/sub on the second branch. */
    __m256d b = stage4(ring, s2, tap4(ring, s3), x, -K0);
    b = stage4(ring, s3, tap4(ring, s4), b, -K1);
    b = stage4(ring, s4, last, b, -K2);
    __m256d wet = _mm256_mul_pd(_mm256_add_pd(b, a), _mm256_set1_pd(gain));
    __m128 mix = _mm256_cvtpd_ps(_mm256_add_pd(wet, d));
    __m128 hi = _mm_cmpge_ps(mix, _mm_set1_ps(0x1p31f));
    mix = _mm_max_ps(_mm_andnot_ps(hi, mix), _mm_set1_ps(-0x1p31f));
    return _mm_blendv_epi8(_mm_cvttps_epi32(mix), _mm_set1_epi32(INT32_MAX),
                           _mm_castps_si128(hi));
}

static inline int split4(int end) { return (unsigned)(end - RING) < 3; }
#endif

EXPORT void dsee_heq(float *ring0, float *ring1, float *hist0, float *hist1,
                     int *lag, int *hidx, const int *delay, double gain,
                     const int32_t *in, int32_t *out, int nframe)
{
    int n;
    int d0 = delay[0], d1 = delay[1], d2 = delay[2], d3 = delay[3];
    int d4 = delay[4], d5 = delay[5], d6 = delay[6];

#if defined(__AVX__)
    /* The last read can wrap to a FUTURE lane (192 kHz), never a past
     * write. The two branches are evaluated in scalar order. */
    int grouped = d0 >= 4 && d1 >= 4 && d2 >= 4 && d3 >= 4 && d4 >= 4 &&
                  d5 >= 4 && d6 >= 4 && d6 <= 20 &&
                  (int64_t)d0 + d1 + d2 + d3 + d4 + d5 < RING &&
                  gain >= 0.0 && gain <= 1.0;
#endif
    for (n = 0; n < nframe; n++) {
        int base = *lag + d0;
        int s0 = base;
        int s1 = base + d1;
        int s2 = s1 + d2;
        int s3 = s2 + d3;
        int s4 = s3 + d4;
        int s5 = s4 + d5;
        int dry = *hidx + d6;

#if defined(__AVX__)
        if (grouped && nframe - n >= 4 && *lag >= 3 && (*hidx >= 3 || n >= d6) &&
            !split4(s0) && !split4(s1) && !split4(s2) && !split4(s3) && !split4(s4)) {
            __m128 lo = _mm_castsi128_ps(_mm_loadu_si128((const __m128i *)(in + 2 * n)));
            __m128 hi = _mm_castsi128_ps(_mm_loadu_si128((const __m128i *)(in + 2 * n + 4)));
            __m128i left = _mm_castps_si128(_mm_shuffle_ps(hi, lo, _MM_SHUFFLE(0, 2, 0, 2)));
            __m128i right = _mm_castps_si128(_mm_shuffle_ps(hi, lo, _MM_SHUFFLE(1, 3, 1, 3)));
            /* Snapshot before writing: at high rates the dry tap can
             * alias a future lane. A wrapped read uses the other copy
             * only once this call itself has written both (n >= d6). */
            __m256d dl = tap4(hist0, dry), dr = tap4(hist1, dry);
            history4(hist0, *hidx, _mm_cvtepi32_ps(left));
            history4(hist1, *hidx, _mm_cvtepi32_ps(right));
            left = channel4(ring0, *lag, s0, s1, s2, s3, s4, s5, dl, left, gain);
            right = channel4(ring1, *lag, s0, s1, s2, s3, s4, s5, dr, right, gain);
            left = _mm_shuffle_epi32(left, 0x1b);
            right = _mm_shuffle_epi32(right, 0x1b);
            _mm_storeu_si128((__m128i *)(out + 2 * n), _mm_unpacklo_epi32(left, right));
            _mm_storeu_si128((__m128i *)(out + 2 * n + 4), _mm_unpackhi_epi32(left, right));
            *lag = *lag == 3 ? RING - 1 : *lag - 4;
            *hidx = *hidx < 4 ? *hidx + 17 : *hidx - 4;
            n += 3;
            continue;
        }
#endif
        /* Symmetric L/R pair — identical taps, mirrored state. */
        out[n * 2 + 0] =
            heq_channel(ring0, hist0, *lag, *hidx, s0, s1, s2, s3, s4, s5, dry,
                        in[n * 2 + 0], gain);
        out[n * 2 + 1] =
            heq_channel(ring1, hist1, *lag, *hidx, s0, s1, s2, s3, s4, s5, dry,
                        in[n * 2 + 1], gain);

        *lag = (*lag <= 0) ? (RING - 1) : (*lag - 1);
        *hidx = (*hidx <= 0) ? 20 : (*hidx - 1);
    }
}
