#include "ext80.h"
#include "biquad_df1.h"

#include <float.h>
#include <math.h>
#include <string.h>

#define P 64
#define EMIN (-16382)
#define EMAX 16383
#define NL 8

typedef struct {
    uint64_t w[NL];
} Big;

static int bitlen64(uint64_t x)
{
    if (x == 0)
        return 0;
    return 64 - __builtin_clzll(x);
}

Ext80 ext80_zero(int sign)
{
    Ext80 z;
    z.sign = sign ? 1 : 0;
    z.mant = 0;
    z.exp = EMIN;
    return z;
}

static int is_zero(Ext80 v)
{
    return v.mant == 0;
}

static void finish_range(int sign, uint64_t mant, int exp, Ext80 *o)
{
    if (mant == 0) {
        *o = ext80_zero(sign);
        return;
    }
    if (exp > EMAX) {
        o->sign = sign;
        o->mant = 0x8000000000000000ull;
        o->exp = 0x7fff;
        return;
    }
    if (exp < EMIN) {
        int shift = EMIN - exp;
        int ovf = 0;
        if (shift > P + 1) {
            *o = ext80_zero(sign);
            return;
        }
        if (shift > 0) {
            uint64_t keep, rem, half;
            if (shift >= 64) {
                keep = 0;
                rem = mant;
                half = 1ull << 63;
                if (shift > 64) {
                    *o = ext80_zero(sign);
                    return;
                }
            } else {
                keep = mant >> shift;
                rem = mant & ((1ull << shift) - 1ull);
                half = 1ull << (shift - 1);
            }
            if (rem > half || (rem == half && (keep & 1ull))) {
                keep += 1ull;
                if (keep == 0) {
                    ovf = 1;
                    keep = 1ull << 63;
                }
            }
            mant = keep;
        }
        exp = EMIN;
        if (ovf) {
            mant >>= 1;
            exp += 1;
        }
        if (mant == 0) {
            *o = ext80_zero(sign);
            return;
        }
    }
    o->sign = sign;
    o->mant = mant;
    o->exp = exp;
}

static void norm_u64(int sign, uint64_t mant, int exp, Ext80 *o)
{
    int bl;
    if (mant == 0) {
        *o = ext80_zero(sign);
        return;
    }
    bl = bitlen64(mant);
    if (bl < P) {
        int sh = P - bl;
        mant <<= sh;
        exp -= sh;
    }
    finish_range(sign, mant, exp, o);
}

static int big_bitlen(const Big *a)
{
    int i;
    for (i = NL - 1; i >= 0; i--) {
        if (a->w[i])
            return i * 64 + bitlen64(a->w[i]);
    }
    return 0;
}

static uint64_t adc(uint64_t *dst, uint64_t v, uint64_t c)
{
    uint64_t s = *dst + v;
    uint64_t c1 = s < *dst;
    uint64_t s2 = s + c;
    uint64_t c2 = s2 < s;
    *dst = s2;
    return c1 | c2;
}

static void big_clear(Big *a)
{
    memset(a->w, 0, sizeof a->w);
}

static void big_add_shift(Big *a, uint64_t mant, int sh)
{
    int li, b, i;
    uint64_t lo, hi, c;
    if (mant == 0 || sh < 0 || sh >= NL * 64)
        return;
    li = sh >> 6;
    b = sh & 63;
    if (b == 0) {
        lo = mant;
        hi = 0;
    } else {
        lo = mant << b;
        hi = mant >> (64 - b);
    }
    c = 0;
    if (li < NL)
        c = adc(&a->w[li], lo, 0);
    if (li + 1 < NL)
        c = adc(&a->w[li + 1], hi, c);
    for (i = li + 2; c && i < NL; i++)
        c = adc(&a->w[i], 0, c);
}

static uint64_t big_round_shr(const Big *a, int shift, int *ovf)
{
    int li, b, half, sticky, j, rem_gt, rem_eq;
    uint64_t keep, low, halfbit, hi;
    *ovf = 0;
    if (shift <= 0)
        return a->w[0];
    li = shift >> 6;
    b = shift & 63;
    rem_gt = 0;
    rem_eq = 0;
    if (b == 0) {
        keep = (li < NL) ? a->w[li] : 0;
        if (li > 0) {
            uint64_t top = a->w[li - 1];
            half = (int)((top >> 63) & 1ull);
            sticky = (top & ((1ull << 63) - 1ull)) != 0;
            for (j = 0; j < li - 1; j++)
                if (a->w[j])
                    sticky = 1;
            if (half && sticky)
                rem_gt = 1;
            else if (half)
                rem_eq = 1;
        }
    } else {
        low = (li < NL) ? a->w[li] : 0;
        hi = (li + 1 < NL) ? a->w[li + 1] : 0;
        keep = (low >> b) | (hi << (64 - b));
        halfbit = 1ull << (b - 1);
        low &= (1ull << b) - 1ull;
        half = (low & halfbit) != 0;
        sticky = (low & (halfbit - 1ull)) != 0;
        for (j = 0; j < li; j++)
            if (a->w[j])
                sticky = 1;
        if (half && sticky)
            rem_gt = 1;
        else if (half)
            rem_eq = 1;
    }
    if (rem_gt || (rem_eq && (keep & 1ull))) {
        keep += 1ull;
        if (keep == 0) {
            *ovf = 1;
            return 1ull << 63;
        }
    }
    return keep;
}

static void norm_big(int sign, const Big *mag, int exp, Ext80 *o)
{
    int bl = big_bitlen(mag);
    int shift, ovf;
    uint64_t mant;
    if (bl == 0) {
        *o = ext80_zero(sign);
        return;
    }
    if (bl > P) {
        shift = bl - P;
        ovf = 0;
        mant = big_round_shr(mag, shift, &ovf);
        exp += shift;
        if (ovf) {
            mant >>= 1;
            exp += 1;
        }
    } else if (bl < P) {
        mant = mag->w[0] << (P - bl);
        exp -= (P - bl);
    } else {
        mant = mag->w[0];
    }
    finish_range(sign, mant, exp, o);
}

/* Same rounding as norm_big for magnitudes that fit in 128 bits (mul + common add). */
static int bitlen_u128(unsigned __int128 x)
{
    if (x == 0)
        return 0;
    if ((uint64_t)(x >> 64))
        return 64 + bitlen64((uint64_t)(x >> 64));
    return bitlen64((uint64_t)x);
}

static void norm_u128(int sign, unsigned __int128 mag, int exp, Ext80 *o)
{
    int bl = bitlen_u128(mag);
    int shift;
    uint64_t mant;
    if (bl == 0) {
        *o = ext80_zero(sign);
        return;
    }
    if (bl > P) {
        unsigned __int128 half, rem, mask;
        uint64_t keep;
        int ovf = 0;
        shift = bl - P;
        keep = (uint64_t)(mag >> shift);
        mask = ((unsigned __int128)1 << shift) - 1;
        rem = mag & mask;
        half = (unsigned __int128)1 << (shift - 1);
        if (rem > half || (rem == half && (keep & 1ull))) {
            keep += 1ull;
            if (keep == 0) {
                ovf = 1;
                keep = 1ull << 63;
            }
        }
        mant = keep;
        exp += shift;
        if (ovf) {
            mant >>= 1;
            exp += 1;
        }
    } else if (bl < P) {
        mant = (uint64_t)mag << (P - bl);
        exp -= (P - bl);
    } else {
        mant = (uint64_t)mag;
    }
    finish_range(sign, mant, exp, o);
}

Ext80 ext80_from_f64(double x)
{
    int sign, e, bl;
    double m;
    uint64_t mi;
    Ext80 o;
    if (isnan(x)) {
        o.sign = 0;
        o.mant = 0xC000000000000000ull;
        o.exp = 0x7fff;
        return o;
    }
    if (x == 0.0)
        return ext80_zero(signbit(x) ? 1 : 0);
    if (isinf(x)) {
        o.sign = x < 0.0;
        o.mant = 0x8000000000000000ull;
        o.exp = 0x7fff;
        return o;
    }
    sign = signbit(x) ? 1 : 0;
    m = frexp(fabs(x), &e);
    mi = (uint64_t)(m * (double)(1ull << 53));
    bl = bitlen64(mi);
    if (bl < P && bl > 0) {
        mi <<= (P - bl);
        e = (e + 10) - (P - bl);
    } else {
        e = e + 10;
    }
    finish_range(sign, mi, e, &o);
    return o;
}

Ext80 ext80_from_f32(float x)
{
    uint32_t u;
    int sign, e;
    uint32_t frac;
    Ext80 o;
    memcpy(&u, &x, 4);
    sign = (int)(u >> 31);
    e = (int)((u >> 23) & 0xffu);
    frac = u & 0x7fffffu;
    if (e == 0 || e == 255)
        return ext80_from_f64((double)x);
    o.sign = sign;
    o.mant = ((uint64_t)(frac | 0x800000u)) << 40;
    o.exp = e - 127;
    return o;
}

Ext80 ext80_from_int(int v)
{
    Ext80 o;
    uint64_t m;
    int bl;
    if (v == 0)
        return ext80_zero(0);
    m = (uint64_t)(v < 0 ? -v : v);
    bl = bitlen64(m);
    if (bl < P)
        m <<= (P - bl);
    norm_u64(v < 0 ? 1 : 0, m, 63 - (P - bl), &o);
    return o;
}

float ext80_to_f32(Ext80 v)
{
    int shift = P - 24;
    int ovf = 0;
    uint64_t keep, rem, half;
    int e, be;
    uint32_t bits;
    float out;
    if (v.mant == 0)
        return v.sign ? -0.f : 0.f;
    keep = v.mant >> shift;
    rem = v.mant & ((1ull << shift) - 1ull);
    half = 1ull << (shift - 1);
    if (rem > half || (rem == half && (keep & 1ull))) {
        keep += 1ull;
        if (keep == 0) {
            ovf = 1;
            keep = 1ull << 63;
        }
    }
    e = v.exp;
    if (ovf) {
        keep >>= 1;
        e += 1;
    }
    if (keep == 0)
        return v.sign ? -0.f : 0.f;
    /* value = keep * 2^(e-23); pack IEEE for normals (probed ≡ ldexp path). */
    while (keep < (1ull << 23) && e > -150) {
        keep <<= 1;
        e--;
    }
    if (keep >= (1ull << 24)) {
        keep >>= 1;
        e++;
    }
    be = e + 127;
    if (be >= 255)
        return v.sign ? (float)(-INFINITY) : (float)INFINITY;
    if (be <= 0) {
        double r = ldexp((double)keep, e - 23);
        if (v.sign)
            r = -r;
        return (float)r;
    }
    bits = ((uint32_t)v.sign << 31) | ((uint32_t)be << 23) |
           ((uint32_t)keep & 0x7fffffu);
    memcpy(&out, &bits, 4);
    return out;
}

Ext80 ext80_add(Ext80 a, Ext80 b)
{
    Big mag;
    int e, da, db, sign;
    Ext80 o;
    if (is_zero(a) && is_zero(b))
        return ext80_zero((a.sign == 1 && b.sign == 1) ? 1 : 0);
    if (is_zero(a))
        return b;
    if (is_zero(b))
        return a;
    e = a.exp < b.exp ? a.exp : b.exp;
    da = a.exp - e;
    db = b.exp - e;
    if (da >= NL * 64)
        return a;
    if (db >= NL * 64)
        return b;
    /* Hot path: both aligned into 128 bits — identical to the Big path. */
    if (da < 64 && db < 64) {
        unsigned __int128 ua = (unsigned __int128)a.mant << da;
        unsigned __int128 ub = (unsigned __int128)b.mant << db;
        unsigned __int128 um;
        if (a.sign == b.sign) {
            um = ua + ub;
            sign = a.sign;
        } else if (ua > ub) {
            um = ua - ub;
            sign = a.sign;
        } else if (ub > ua) {
            um = ub - ua;
            sign = b.sign;
        } else {
            return ext80_zero(0);
        }
        norm_u128(sign, um, e, &o);
        return o;
    }
    big_clear(&mag);
    if (a.sign == b.sign) {
        big_add_shift(&mag, a.mant, da);
        big_add_shift(&mag, b.mant, db);
        sign = a.sign;
    } else if (da == db) {
        if (a.mant == b.mant)
            return ext80_zero(0);
        if (a.mant > b.mant) {
            big_add_shift(&mag, a.mant - b.mant, da);
            sign = a.sign;
        } else {
            big_add_shift(&mag, b.mant - a.mant, db);
            sign = b.sign;
        }
    } else if (da > db) {
        Big sb;
        big_add_shift(&mag, a.mant, da);
        big_clear(&sb);
        big_add_shift(&sb, b.mant, db);

        {
            uint64_t br = 0;
            int i;
            for (i = 0; i < NL; i++) {
                uint64_t bi = sb.w[i];
                uint64_t s = mag.w[i] - bi;
                uint64_t br1 = mag.w[i] < bi;
                uint64_t s2 = s - br;
                uint64_t br2 = s < br;
                mag.w[i] = s2;
                br = br1 | br2;
            }
        }
        sign = a.sign;
    } else {
        Big sa;
        big_clear(&sa);
        big_add_shift(&sa, a.mant, da);
        big_add_shift(&mag, b.mant, db);
        {
            uint64_t br = 0;
            int i;
            for (i = 0; i < NL; i++) {
                uint64_t bi = sa.w[i];
                uint64_t s = mag.w[i] - bi;
                uint64_t br1 = mag.w[i] < bi;
                uint64_t s2 = s - br;
                uint64_t br2 = s < br;
                mag.w[i] = s2;
                br = br1 | br2;
            }
        }
        sign = b.sign;
    }
    norm_big(sign, &mag, e, &o);
    return o;
}

Ext80 ext80_sub(Ext80 a, Ext80 b)
{
    b.sign = b.sign ? 0 : 1;
    return ext80_add(a, b);
}

Ext80 ext80_mul(Ext80 a, Ext80 b)
{
    unsigned __int128 p;
    int sign;
    Ext80 o;
    if (is_zero(a) || is_zero(b))
        return ext80_zero(a.sign ^ b.sign);
    sign = a.sign ^ b.sign;
    p = (unsigned __int128)a.mant * b.mant;
    norm_u128(sign, p, a.exp + b.exp - 63, &o);
    return o;
}

void dsee_biquad_apply_gain(float *dst, const float *src, float gain, int n)
{
    int i;
    for (i = 0; i < n; i++)
        dst[i] = (float)((double)src[i] * (double)gain);
}

/* The DF1 coefficients and delays come from binary32. Their normalized
 * significands have 40 trailing zero bits. A 24x24 product has 47 or 48
 * significant bits, so normalization loses no bits and needs no rounding.
 * Keep the general path for anything outside that representation. */
static inline Ext80 df1_mul(Ext80 a, Ext80 b)
{
    if (is_zero(a) || is_zero(b))
        return ext80_zero(a.sign ^ b.sign);
    if (((a.mant | b.mant) & ((1ull << 40) - 1)) ||
        !(a.mant & b.mant & (1ull << 63)) ||
        a.exp < -149 || a.exp > 127 || b.exp < -149 || b.exp > 127)
        return ext80_mul(a, b);

    uint64_t product = (a.mant >> 40) * (b.mant >> 40);
    int carry = (int)(product >> 47);
    Ext80 out = {a.sign ^ b.sign, product << (17 - carry), a.exp + b.exp + carry};
    return out;
}

void dsee_biquad_df1_soft(float *buf, int n, const float coef[4], float state[2])
{
    Ext80 ec0 = ext80_from_f32(coef[0]), ec1 = ext80_from_f32(coef[1]);
    Ext80 ec2 = ext80_from_f32(coef[2]), ec3 = ext80_from_f32(coef[3]);
    float x1 = state[0], x2 = state[1];
    Ext80 ex1 = ext80_from_f32(x1), ex2 = ext80_from_f32(x2);
    int i;
    for (i = 0; i < n; i++) {
        Ext80 w = ext80_sub(ext80_sub(ext80_from_f32(buf[i]), df1_mul(ec2, ex1)),
                            df1_mul(ec3, ex2));
        float wf = ext80_to_f32(w);
        Ext80 y;
        if ((double)wf > -1.0e-40 && (double)wf < 1.0e-40)
            wf = 0.f;
        Ext80 next = ext80_from_f32(wf);
        y = ext80_add(ext80_add(df1_mul(ec0, ex1), next),
                      df1_mul(ec1, ex2));
        buf[i] = ext80_to_f32(y);
        ex2 = ex1;
        ex1 = next;
        x2 = x1;
        x1 = wf;
    }
    state[0] = x1;
    state[1] = x2;
}

/* Only use the known MinGW x87 ABI, with no reassociation. Other builds
 * and non-default FP environments retain the software implementation. */
#if defined(__MINGW64__) && defined(__x86_64__) && defined(__GNUC__) && \
    !defined(__clang__) && !defined(__FAST_MATH__) && LDBL_MANT_DIG == 64 && \
    LDBL_MAX_EXP == 16384 && FLT_EVAL_METHOD == 0 && DBL_MANT_DIG == 53 && \
    FLT_MANT_DIG == 24 && !defined(DSEE_SOFT_DF1)
#include <immintrin.h>
#define DSEE_X87_DF1 1

/* norm_u128/norm_big have a special carry path when rounding up across a
 * binade boundary. Only an exact power of two can be the hardware result
 * in that case. Replay from this sample rather than assuming IEEE behavior. */
static inline int df1_boundary(long double v)
{
    /* For eligible inputs, all nonzero partial sums lie within the normal
     * binary64 range. Narrow a copy only for this conservative test: a
     * power of two stays exact, a near miss may cause a harmless replay.
     * Keep the original extended value for the next operation. */
    double probe = (double)v;
    uint64_t bits;
    memcpy(&bits, &probe, sizeof bits);
    return (bits << 12) == 0 && (bits << 1) != 0;
}

static inline float df1_round(long double v)
{
    if (fabsl(v) >= 0x1p-126L || v == 0.0L)
        return (float)v;
    /* A direct store rounds only once. The reference first rounds to 24
     * significant bits, then shifts/rounds into the subnormal range. */
    Ext80 e;
    uint16_t se;
    memcpy(&e.mant, &v, 8);
    memcpy(&se, (const unsigned char *)&v + 8, 2);
    e.sign = se >> 15;
    e.exp = (se & 0x7fff) - 16383;
    return ext80_to_f32(e);
}

/* Keep all long double operations inside the precision-control interval.
 * Products of two binary32 values are exact (<=48 bits). Each +/- rounds
 * to 64 significant bits, in the same order as the software recurrence. */
__attribute__((noipa)) static int df1_x87(float *buf, int n, const float c[4],
                                          float state[2])
{
    float x1 = state[0], x2 = state[1];
    int i;
    for (i = 0; i < n; i++) {
        if (!isfinite(buf[i]))
            break;
        long double a = (long double)buf[i] - (long double)c[2] * x1;
        long double w = a - (long double)c[3] * x2;
        if (df1_boundary(a) || df1_boundary(w))
            break;
        float wf = df1_round(w);
        if (!isfinite(wf))
            break;
        if ((double)wf > -1.0e-40 && (double)wf < 1.0e-40)
            wf = 0.f;
        long double b = (long double)c[0] * x1 + wf;
        long double y = b + (long double)c[1] * x2;
        if (df1_boundary(b) || df1_boundary(y))
            break;
        buf[i] = df1_round(y);
        x2 = x1;
        x1 = wf;
    }
    state[0] = x1;
    state[1] = x2;
    return i;
}

static inline uint64_t df1_mag(double a)
{
    uint64_t bits;
    memcpy(&bits, &a, sizeof bits);
    return bits & 0x7fffffffffffffffull;
}

/* Certify one pair of ordered sums against the 64-significand-bit path.
 * If U(a) <= 2 U(z), the two results differ by < 2 binary64 ulps
 * at z. Otherwise the second (at most 48-bit) product is comparable
 * to a and the exact difference lies on the U(a) lattice. Every
 * binary32 half-step is then either aligned to that lattice or so
 * fine that z itself fails the grid check. See BIT_EXACT.md.
 * Exclude first-sum powers of two (soft normalizer carry) and restrict
 * |z| to [2^-125, 2^127). Reject each half-step and its two neighbors. */
#define DF1_LOW ((1023LL - 125) << 52)
#define DF1_HIGH ((1023LL + 127) << 52)
#define DF1_GRID_MASK ((1LL << 28) - 1)
#define DF1_GUARD 1LL
static inline int df1_certified(double a, double z, int first)
{
    uint64_t u = df1_mag(a), v = df1_mag(z);
    /* As in df1_cert4: one exact product and a single add need only
     * reject the grid itself. No preceding rounded partial sum exists. */
    const uint64_t guard = first ? 0 : DF1_GUARD;
    return (first || (u << 12) != 0) &&
           v - DF1_LOW < DF1_HIGH - DF1_LOW &&
           ((v + guard) & DF1_GRID_MASK) > 2 * guard;
}

/* For (+/-1,0), a gap of 28 takes at most 24+28+1 bits.
 * For (+/-1 or -2, 0 or 1), both delays within 13 of wf put
 * every term on the grid 2^(Ewf-36), with |sum| < 2^(Ewf+16).
 * Thus both ordered additions are exact in binary64 and Ext80.
 * Subnormals lie on the coarser binary32 grid 2^-149. */
static inline int df1_near(float x, float wf, unsigned gap)
{
    uint32_t a, b;
    memcpy(&a, &x, sizeof a);
    memcpy(&b, &wf, sizeof b);
    a &= 0x7fffffffu;
    b &= 0x7fffffffu;
    return a == 0 || a - b + (gap << 23) <= (gap << 24);
}

/* Each multiplicand was binary32. Its product with another binary32
 * is exact in double, so an explicit double FMA drops no rounding step.
 * Do not fuse or reassociate the two ordered additions. */
static inline double df1_madd(double x, double y, double z)
{
#ifdef __FMA__
    return __builtin_fma(x, y, z);
#else
    return x * y + z;
#endif
}

/* Second chance on the scalar path. Subtract the larger-magnitude
 * operand from the rounded sum. The subtraction is exact (FastTwoSum);
 * recovering the smaller operand proves no bits were lost. Check both
 * sums and keep the same normal range, even at exact halfway values. */
static inline int df1_exact_add(double x, double y, double r)
{
    return fabs(x) >= fabs(y) ? r - x == y : r - y == x;
}

static __attribute__((noinline)) int
df1_exact3(double x, double p, double q, double a, double z)
{
    return df1_mag(z) - DF1_LOW < DF1_HIGH - DF1_LOW &&
           df1_exact_add(x, p, a) && df1_exact_add(a, q, z);
}

enum df1_form { DF1_FIRST, DF1_DYADIC, DF1_GENERAL };

/* Stop BEFORE writing either output or delays for an uncertain sample.
 * The caller resumes with the original x87/soft path for the suffix. */
static inline __attribute__((always_inline)) int
df1_fast(float *buf, int n, const float c[4], float state[2], enum df1_form form)
{
    const double c0 = c[0], c1 = c[1], neg2 = -c[2], neg3 = -c[3];
    double x1 = state[0], x2 = state[1];
    int i;
    for (i = 0; i < n; i++) {
        double a = df1_madd(neg2, x1, buf[i]);
        double w = form == DF1_FIRST ? a : df1_madd(neg3, x2, a);
        if (!df1_certified(a, w, form == DF1_FIRST) &&
            !df1_exact3(buf[i], neg2 * x1, neg3 * x2, a, w))
            break;
        float wf = (float)w; /* Normal, above the flush threshold. */
        if (form == DF1_FIRST) {
            /* (c0,c1,c3)=(+/-1,0,0): w is nonzero, so subtracting
             * signed zero cannot matter. Exact cancellation in wf +/- x1
             * gives +0 under RN, unchanged by adding either zero. */
            if (!df1_near((float)x1, wf, 28))
                break;
            buf[i] = wf + (float)c0 * (float)x1;
        } else {
            double b = df1_madd(c0, x1, wf);
            double y = df1_madd(c1, x2, b);
            if (form == DF1_DYADIC) {
                if (!df1_near((float)x1, wf, 13) || !df1_near((float)x2, wf, 13))
                    break;
            } else if (!df1_certified(b, y, 0) && !df1_exact3(wf, c0 * x1, c1 * x2, b, y))
                break;
            buf[i] = (float)y;
        }
        x2 = x1;
        x1 = wf;
    }
    state[0] = (float)x1;
    state[1] = (float)x2;
    return i;
}

static int df1_disjoint(const float *a, int na, const float *b, int nb)
{
    return (uintptr_t)(a + na) <= (uintptr_t)b || (uintptr_t)(b + nb) <= (uintptr_t)a;
}

/* With zero delays, either sign of zero becomes +0 at the wf clamp.
 * Both subsequent additions therefore also produce +0 under RN-even. */
static int df1_silent(const float *buf, int n)
{
    uint32_t any = 0;
    for (int i = 0; i < n; i++) {
        uint32_t bits;
        memcpy(&bits, &buf[i], sizeof bits);
        any |= bits;
    }
    return (any << 1) == 0;
}

static int df1_eligible(const float c[4], const float state[2])
{
    /* Nonzero products are multiples of 2^-204 and below 2^160, so
     * alignment plus the significand always fits the 512-bit soft Big. */
    for (int i = 0; i < 4; i++) {
        float x = fabsf(c[i]);
        if (x != 0 && !(x >= 0x1p-32f && x <= 0x1p32f))
            return 0;
    }
    return isfinite(state[0]) && isfinite(state[1]);
}
#endif

void dsee_biquad_df1_section(float *buf, int n, const float coef[4], float state[2])
{
#ifdef DSEE_X87_DF1
    unsigned short saved;
    __asm__ volatile("fnstcw %0" : "=m"(saved));
    /* Masked exceptions, RN-even, no SSE FTZ/DAZ. Change only this thread's
     * x87 precision, never the SSE environment or the rest of the pipeline. */
    if ((saved & 0x0c3f) == 0x003f && (_mm_getcsr() & 0xffc0) == 0x1f80 &&
        df1_eligible(coef, state)) {
        /* An intermediate state write must not change the rest of the
         * input or the coefficients when transitioning to the fallback. */
        if (n > 0 && df1_disjoint(buf, n, state, 2) &&
            df1_disjoint(buf, n, coef, 4) && df1_disjoint(coef, 4, state, 2)) {
            if (state[0] == 0.f && state[1] == 0.f && df1_silent(buf, n)) {
                memset(buf, 0, (size_t)n * sizeof *buf);
                state[1] = n == 1 ? state[0] : 0.f;
                state[0] = 0.f;
                return;
            }
            int simple = (fabsf(coef[0]) == 1.f || coef[0] == -2.f) &&
                         (coef[1] == 0.f || coef[1] == 1.f);
            int fast;
            if (fabsf(coef[0]) == 1.f && coef[1] == 0.f && coef[3] == 0.f)
                fast = df1_fast(buf, n, coef, state, DF1_FIRST);
            else if (simple)
                fast = df1_fast(buf, n, coef, state, DF1_DYADIC);
            else
                fast = df1_fast(buf, n, coef, state, DF1_GENERAL);
            if (fast == n)
                return;
            buf += fast;
            n -= fast;
        }
        unsigned short extended = saved | 0x0300;
        __asm__ volatile("fldcw %0" :: "m"(extended) : "memory");
        int done = df1_x87(buf, n, coef, state);
        __asm__ volatile("fldcw %0" :: "m"(saved) : "memory");
        if (done == n)
            return;
        buf += done;
        n -= done;
    }
#endif
    dsee_biquad_df1_soft(buf, n, coef, state);
}

/* Check the two independent halves of each magnitude in one packed
 * comparison. The low word keeps the original modulo-2^28 grid test.
 * The high word h adds 2^31-H modulo 2^32, so h >= H becomes negative
 * and L <= h < H maps to the top H-L positive integers. Both halves
 * must pass: reduce with movemask_ps, not movemask_pd. */
#define DF1_WORD_BIAS(g) ((INT64_MAX - DF1_HIGH + 1) | (g))
#define DF1_WORD_MASK (~0xffffffffLL | DF1_GRID_MASK)
#define DF1_WORD_LIMIT(g) (((INT64_MAX - (DF1_HIGH - DF1_LOW)) & ~0xffffffffLL) | (2 * (g)))

/* Reject a zero low word of a: this includes every power of two.
 * Comparing both words against zero is conservative and needs no
 * shuffles or 64-bit comparisons. Nonzero eligible a is normal. */
#if defined(DSEE_X87_DF1) && defined(__FMA__) && defined(__SSE4_2__)
static inline __m128i df1_cert2(__m128d a, __m128d z, int first)
{
    const __m128i mag = _mm_set1_epi64x(INT64_MAX);
    __m128i v = _mm_and_si128(_mm_castpd_si128(z), mag);
    const int guard = first ? 0 : DF1_GUARD;
    __m128i words = _mm_add_epi32(v, _mm_set1_epi64x(DF1_WORD_BIAS(guard)));
    words = _mm_and_si128(words, _mm_set1_epi64x(DF1_WORD_MASK));
    __m128i ok = _mm_cmpgt_epi32(words, _mm_set1_epi64x(DF1_WORD_LIMIT(guard)));
    /* For a == z cancellation is impossible and a zero mantissa fails
     * the grid test already. */
    if (first)
        return ok;
    __m128i empty = _mm_cmpeq_epi32(_mm_castpd_si128(a), _mm_setzero_si128());
    return _mm_andnot_si128(empty, ok);
}

static inline __m128 df1_pair(float l, float r)
{
    return _mm_setr_ps(l, r, 0.f, 0.f);
}

static inline __attribute__((always_inline)) int
stereo_prefix(float *l, float *r, int n, const float c[4], float ls[2], float rs[2],
              enum df1_form form)
{
    /* As in bank_prefix, the f32 FMA carries the recurrence. Check a
     * separate f64 witness in parallel before committing either lane.
     * A non-grid witness excludes double rounding to a midpoint/power.
     * wf +/- prev is exact in Ext80 for gaps <= 39; for larger gaps
     * the smaller addend cannot affect RN24. Replay zero fractions
     * (including powers of two) for the software carry special case. */
    if (form == DF1_FIRST) {
        __m128 prev = df1_pair(ls[0], rs[0]), older = df1_pair(ls[1], rs[1]);
        const __m128 n2 = _mm_set1_ps(-c[2]), f0 = _mm_set1_ps(c[0]);
        const __m128d neg = _mm_set1_pd(-c[2]);
        int i;
        for (i = 0; i < n; i++) {
            __m128 in = df1_pair(l[i], r[i]);
            __m128d w = _mm_fmadd_pd(neg, _mm_cvtps_pd(prev), _mm_cvtps_pd(in));
            __m128 wf = _mm_fmadd_ps(n2, prev, in);
            __m128 out = _mm_fmadd_ps(f0, prev, wf);
            __m128i frac = _mm_and_si128(_mm_castps_si128(out), _mm_set1_epi32(0x7fffff));
            __m128i ok = _mm_and_si128(df1_cert2(w, w, 1),
                _mm_cvtepi32_epi64(_mm_cmpgt_epi32(frac, _mm_setzero_si128())));
            if (_mm_movemask_ps(_mm_castsi128_ps(ok)) != 15)
                break;
            _mm_store_ss(l + i, out);
            _mm_store_ss(r + i, _mm_shuffle_ps(out, out, 0x55));
            older = prev;
            prev = wf;
        }
        if (i) {
            float delays[4];
            _mm_storeu_ps(delays, _mm_unpacklo_ps(prev, older));
            memcpy(ls, delays, 2 * sizeof(float));
            memcpy(rs, delays + 2, 2 * sizeof(float));
        }
        return i;
    }
    __m128d x1 = _mm_cvtps_pd(df1_pair(ls[0], rs[0]));
    __m128d x2 = _mm_cvtps_pd(df1_pair(ls[1], rs[1]));
    __m128d c0 = _mm_set1_pd(c[0]), c1 = _mm_set1_pd(c[1]);
    __m128d neg2 = _mm_set1_pd(-c[2]), neg3 = _mm_set1_pd(-c[3]);
    int i;
    for (i = 0; i < n; i++) {
        __m128d a = _mm_fmadd_pd(neg2, x1, _mm_cvtps_pd(df1_pair(l[i], r[i])));
        __m128d w = _mm_fmadd_pd(neg3, x2, a);
        __m128 wf = _mm_cvtpd_ps(w);
        __m128d next = _mm_cvtps_pd(wf);
        __m128i ok = df1_cert2(a, w, 0);
        __m128d b = _mm_fmadd_pd(c0, x1, next);
        __m128d y = _mm_fmadd_pd(c1, x2, b);
        if (form == DF1_GENERAL) {
            ok = _mm_and_si128(ok, df1_cert2(b, y, 0));
        } else {
            /* Conservative subset of df1_near: use a ratio bound
             * rather than extracting the encoded exponents. Zero or very distant => scalar. */
            __m128d mask = _mm_set1_pd(-0.0);
            __m128d abs1 = _mm_andnot_pd(mask, x1), abs2 = _mm_andnot_pd(mask, x2);
            __m128d small = _mm_min_pd(abs1, abs2);
            __m128d large = _mm_max_pd(abs1, abs2);
            __m128d v = _mm_andnot_pd(mask, next);
            __m128d lo = _mm_mul_pd(v, _mm_set1_pd(0x1p-13));
            __m128d hi = _mm_mul_pd(v, _mm_set1_pd(0x1p13));
            ok = _mm_and_si128(ok, _mm_castpd_si128(_mm_cmple_pd(lo, small)));
            ok = _mm_and_si128(ok, _mm_castpd_si128(_mm_cmple_pd(large, hi)));
        }
        if (_mm_movemask_ps(_mm_castsi128_ps(ok)) != 15)
            break;
        __m128 out = _mm_cvtpd_ps(y);
        _mm_store_ss(l + i, out);
        _mm_store_ss(r + i, _mm_shuffle_ps(out, out, 0x55));
        x2 = x1;
        x1 = next;
    }
    if (i) {
        __m128 states = _mm_unpacklo_ps(_mm_cvtpd_ps(x1), _mm_cvtpd_ps(x2));
        float delays[4];
        _mm_storeu_ps(delays, states);
        memcpy(ls, delays, 2 * sizeof(float));
        memcpy(rs, delays + 2, 2 * sizeof(float));
    }
    return i;
}
#endif

void dsee_biquad_df1_stereo(float *l, float *r, int n, const float c[4],
                             float ls[2], float rs[2])
{
    int i = 0;
#if defined(DSEE_X87_DF1) && defined(__FMA__) && defined(__SSE4_2__)
    unsigned short cw;
    __asm__ volatile("fnstcw %0" : "=m"(cw));
    if ((cw & 0x0c3f) == 0x003f && (_mm_getcsr() & 0xffc0) == 0x1f80 &&
        df1_eligible(c, ls) && isfinite(rs[0]) && isfinite(rs[1])) {
        if (fabsf(c[0]) == 1.f && c[1] == 0.f && c[3] == 0.f)
            i = stereo_prefix(l, r, n, c, ls, rs, DF1_FIRST);
        else if ((fabsf(c[0]) == 1.f || c[0] == -2.f) && (c[1] == 0.f || c[1] == 1.f))
            i = stereo_prefix(l, r, n, c, ls, rs, DF1_DYADIC);
        else
            i = stereo_prefix(l, r, n, c, ls, rs, DF1_GENERAL);
    }
#endif
    /* Neither channel has committed the uncertain sample. */
    if (i < n) {
        dsee_biquad_df1_section(l + i, n - i, c, ls);
        dsee_biquad_df1_section(r + i, n - i, c, rs);
    }
}

#if defined(DSEE_X87_DF1) && defined(__FMA__) && !defined(DSEE_NO_AVX2_BANK)
#define DSEE_DF1_BANK 1
#define BANK_TARGET __attribute__((target("avx2,fma")))

/* Same two-word predicate as df1_cert2, for four independent chains. */
static inline BANK_TARGET __m256i df1_cert4(__m256d a, __m256d z, int first)
{
    __m256i v = _mm256_castpd_si256(z) & INT64_MAX;
    /* One exact product plus one add: if the 64-bit-significand result
     * lands on a binary32 midpoint or binade edge, RN53 of the exact
     * sum must hit it too. Reject those grid points, not a neighborhood. */
    const int guard = first ? 0 : DF1_GUARD;
    __m256i words = _mm256_add_epi32(v, _mm256_set1_epi64x(DF1_WORD_BIAS(guard)));
    __m256i ok = _mm256_cmpgt_epi32(words & DF1_WORD_MASK,
                                   _mm256_set1_epi64x(DF1_WORD_LIMIT(guard)));
    if (first)
        return ok;
    __m256i empty = _mm256_cmpeq_epi32(_mm256_castpd_si256(a), _mm256_setzero_si256());
    return _mm256_andnot_si256(empty, ok);
}

static inline BANK_TARGET __m256d bank_coef(float a, float b)
{
    return _mm256_setr_pd(a, a, b, b);
}

static inline __m128 bank_load(float *const v[4], int i)
{
    return _mm_setr_ps(v[0][i], v[1][i], v[2][i], v[3][i]);
}

static inline void bank_store(float *const v[4], int i, __m128 f)
{
    for (int k = 0; k < 4; k++)
        v[k][i] = f[k];
}

/* A failed output certificate cannot invalidate the feedback state.
 * For a failed feedback certificate, recompute both values from the
 * original sample. Commit nothing if a delay cannot re-enter SIMD. */
static BANK_TARGET __attribute__((noinline)) int
bank_repair(float *const v[4], int i, const float *c, const float *s,
            __m128 x1, __m128 x2, __m128 *next, __m128 out, int mask, int fb)
{
    for (int k = 0; k < 4; k++, mask >>= 2, fb >>= 2) {
        if ((mask & 3) == 3)
            continue;
        const float *a = k < 2 ? c : s;
        if ((fb & 3) != 3) {
            float state[] = {x1[k], x2[k]}, sample = v[k][i];
            if (!isfinite(sample))
                return 0;
            dsee_biquad_df1_soft(&sample, 1, a, state);
            if (!isfinite(state[0]))
                return 0;
            (*next)[k] = state[0];
            out[k] = sample;
        } else {
            Ext80 p = df1_mul(ext80_from_f32(a[0]), ext80_from_f32(x1[k]));
            Ext80 q = df1_mul(ext80_from_f32(a[1]), ext80_from_f32(x2[k]));
            out[k] = ext80_to_f32(ext80_add(ext80_add(p, ext80_from_f32((*next)[k])), q));
        }
    }
    bank_store(v, i, out);
    return 1;
}

static BANK_TARGET int bank_prefix(float *const v[4], float *const d[4], int j,
                                    const float *c, const float *s, int n)
{
    __m128 prev = bank_load(d, j), older = bank_load(d, j + 1);
    __m256d c0 = bank_coef(c[0], s[0]), c1 = bank_coef(c[1], s[1]);
    __m256d neg2 = bank_coef(-c[2], -s[2]), neg3 = bank_coef(-c[3], -s[3]);
    int first = fabsf(c[0]) == 1.f && c[1] == 0.f && c[3] == 0.f &&
                fabsf(s[0]) == 1.f && s[1] == 0.f && s[3] == 0.f;
    __m128 n2 = _mm256_cvtpd_ps(neg2), f0 = _mm256_cvtpd_ps(c0);
    /* Bound replay work on sustained silence or repeated rejection. */
    int i, budget = 3;
    for (i = 0; i < n; i++) {
        __m128 input = bank_load(v, i);
        __m256d x1 = _mm256_cvtps_pd(prev), x2 = _mm256_cvtps_pd(older);
        __m256d a = _mm256_fmadd_pd(neg2, x1, _mm256_cvtps_pd(input));
        __m256d w = first ? a : _mm256_fmadd_pd(neg3, x2, a);
        __m256i feedback = df1_cert4(a, w, first), ok = feedback;
        __m128 wf, out;
        if (first) {
            /* The f32 recurrence runs independently of its f64 witness.
             * For the output, wf +/- prev is exact in 64 significant bits
             * for exponent gaps <= 39; beyond that the larger f32 wins.
             * Replay powers of two for the software carry case. */
            wf = _mm_fmadd_ps(n2, prev, input);
            out = _mm_fmadd_ps(f0, prev, wf);
            __m128i frac = _mm_and_si128(_mm_castps_si128(out), _mm_set1_epi32(0x7fffff));
            ok &= _mm256_cvtepi32_epi64(_mm_cmpgt_epi32(frac, _mm_setzero_si128()));
        } else {
            wf = _mm256_cvtpd_ps(w);
            __m256d b = _mm256_fmadd_pd(c0, x1, _mm256_cvtps_pd(wf));
            __m256d y = _mm256_fmadd_pd(c1, x2, b);
            ok &= df1_cert4(b, y, 0);
            out = _mm256_cvtpd_ps(y);
        }
        int mask = _mm256_movemask_ps(_mm256_castsi256_ps(ok));
        if (__builtin_expect(mask != 255, 0)) {
            int fb = _mm256_movemask_ps(_mm256_castsi256_ps(feedback));
            if (!budget || !fb || !bank_repair(v, i, c, s, prev, older, &wf, out, mask, fb))
                break;
            budget--;
        } else {
            bank_store(v, i, out);
        }
        older = prev;
        prev = wf;
    }
    if (i) {
        bank_store(d, j, prev);
        bank_store(d, j + 1, older);
    }
    return i;
}

static int bank_enabled(void)
{
    unsigned short cw;
    __asm__ volatile("fnstcw %0" : "=m"(cw));
    return __builtin_cpu_supports("avx2") && (cw & 0x0c3f) == 0x003f &&
           (_mm_getcsr() & 0xffc0) == 0x1f80;
}
#else
static int bank_enabled(void) { return 0; }
#endif

/* The two stereo spans are either disjoint or the producer (first pair)
 * is strictly ahead of its consumer. Never reverse the two suffix calls. */
static inline void bank_run(float *const v[4], float *const d[4], int j,
                            const float *a, const float *b, int n, int fast)
{
    int i = 0;
#ifdef DSEE_DF1_BANK
    if (fast && df1_eligible(a, d[0] + j) && df1_eligible(b, d[2] + j) &&
        isfinite(d[1][j]) && isfinite(d[1][j + 1]) &&
        isfinite(d[3][j]) && isfinite(d[3][j + 1]))
        i = bank_prefix(v, d, j, a, b, n);
#endif
    if (i < n) {
        dsee_biquad_df1_stereo(v[0] + i, v[1] + i, n - i, a, d[0] + j, d[1] + j);
        dsee_biquad_df1_stereo(v[2] + i, v[3] + i, n - i, b, d[2] + j, d[3] + j);
    }
}

void dsee_biquad_df1_bank(float *const audio[4], float *const delays[4],
                           const float *analysis, const float *side)
{
    int fast = bank_enabled();
    for (int s = 0; s < 4; s++)
        bank_run(audio, delays, 2 * s, analysis + 4 * s, side + 4 * s, 128, fast);
}

void dsee_biquad_df1_post(float *l, float *r, const float *c, float *ls, float *rs)
{
    /* Keep the specialized first-order section. Avoid repeated repairs on
     * likely silence; the test selects a schedule, never skips a sample. */
    int fast = bank_enabled() && l[0] != 0.f && r[0] != 0.f;
    dsee_biquad_df1_stereo(l, r, 128, c, ls, rs);
    if (!fast) {
        for (int s = 1; s < 4; s++)
            dsee_biquad_df1_stereo(l, r, 128, c + 4 * s, ls + 2 * s, rs + 2 * s);
        return;
    }

    /* Wavefront over the three remaining sections. The next sample indices
     * (A,B,C) after each span are (8,0,0), (72,64,0), (128,64,56),
     * (128,128,120), (128,128,128). A and C use disjoint ranges when
     * paired; adjacent sections have an eight-sample lead in the same
     * buffer, so every read sees its predecessor's rounded f32 output. */
    dsee_biquad_df1_stereo(l, r, 8, c + 4, ls + 2, rs + 2);
    static const struct { int a, start_a, b, start_b, len; } spans[] = {
        {1,  8, 2,  0, 64},
        {1, 72, 3,  0, 56},
        {2, 64, 3, 56, 64},
    };
    for (int k = 0; k < 3; k++) {
        int a = spans[k].a, b = spans[k].b;
        int x = spans[k].start_a, y = spans[k].start_b;
        float *v[] = {l + x, r + x, l + y, r + y};
        float *d[] = {ls + 2 * a, rs + 2 * a, ls + 2 * b, rs + 2 * b};
        bank_run(v, d, 0, c + 4 * a, c + 4 * b, spans[k].len, fast);
    }
    dsee_biquad_df1_stereo(l + 120, r + 120, 8, c + 12, ls + 6, rs + 6);
}
