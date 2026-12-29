#include "upsample.h"
#include "biquad_df1.h"
#include "band_frame.h"
#include "dsx.h"
#include "dsee_kern.h"
#include "mem_io.h"

#if defined(__AVX__)
#include <immintrin.h>
#endif
#include <string.h>
#include <stdio.h>
#include <stdlib.h>

#ifdef _WIN32
#include <windows.h>
static double f80_now(void)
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
static double f80_now(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + (double)ts.tv_nsec * 1e-9;
}
#endif

void dsee_upsample(const float *h, int N, int S, const float *x, float *y,
                   int accumulate, int niter);
void dsee_biquad(const float *coef, float gain, float *buf, const float *src,
                 float *st, int n);
void dsee_fir21(const float *c, int stride, const float *in, float *out);

__declspec(dllexport) void dsee_f80_pipeline(uint8_t *mem, float *pcm,
                                             int n_in_ch, int n_out_ch)
{
    dsx_f80_hop(mem, pcm, n_in_ch, n_out_ch, getenv("F80_DETAIL") != NULL);
}

void dsx_f80_hop(uint8_t *mem, float *pcm, int n_in_ch, int n_out_ch,
                 int do_detail)
{
    int c = DSX_CTX;
    int nslots = (int)dsx_ru32(mem, DSX_OFF_NSLOTS);
    int up = (int)dsx_ru32(mem, c + F80_OFF_UP_FACTOR);
    int n8 = (int)dsx_ru32(mem, c + F80_OFF_N8);
    int n12 = (int)dsx_ru32(mem, c + F80_OFF_N12);
    int path = (int)dsx_ru32(mem, c + DSX_OFF_PATH_MODE);
    int off_up = (int)dsx_ru32(mem, c + F80_OFF_OFF_UP);
    int off_low = (int)dsx_ru32(mem, c + F80_OFF_OFF_LOW);
    int gate = (int)dsx_ru32(mem, DSX_OFF_GATE);
    int stride = nslots;
    int k, i;
    /* F80_DETAIL: sub-timers + print. DSEE_PROFILE (frame.c) stays quiet here. */
    double sec_up1 = 0, sec_bq = 0, sec_fir = 0, sec_up2 = 0, sec_misc = 0, t0;

    /* Pair the recursive stages only for disjoint buffers laid out by
     * alloc_buffers. Each slot has a 2992-byte output, 1232-byte input
     * and 44-byte FIR table. Nonstandard contexts retain slot order. */
    int paired = nslots == 2 && n_in_ch == 128 && (up == 2 || up == 4) &&
                 (n8 == 12 || n8 == 16) && (n12 == 12 || n12 == 14) &&
                 off_up >= 0 && off_up <= F80_OUTPUT_BYTES / 4 - up * 128 &&
                 dsx_ru32(mem, c + F80_OFF_BQ_NSEC) == 1 &&
                 dsx_ru32(mem, c + F80_OFF_BQ_COEF) >= F80_AUDIO_END &&
                 dsx_ru32(mem, c + F80_OFF_ENERGY4_COEF) >= F80_AUDIO_END &&
                 dsx_ru32(mem, c + F80_OFF_UP1_COEF) >= F80_AUDIO_END;
    for (k = 0; paired && k < 2; k++) {
        int u = c + F80_SLOT_STAGE1 + k * DSX_SLOT;
        uint32_t dst = F80_AUDIO_BASE + k * F80_AUDIO_STRIDE;
        paired = dsx_ru32(mem, u - 4) == dst && dsx_ru32(mem, u) == dst + F80_OUTPUT_BYTES &&
                 dsx_ru32(mem, u + 4) == dst + F80_OUTPUT_BYTES + F80_INPUT_BYTES;
    }
    float *filtered[2];
    /* One worker per file: no thread team or barriers twice per 128 samples.
     * Keep both slots on the same side of the shared gain/PRNG updates. */
    for (k = 0; k < nslots; k++) {
        int u = c + F80_SLOT_STAGE1 + k * DSX_SLOT;
        int src = (int)dsx_ru32(mem, u);
        int dst = (int)dsx_ru32(mem, u - 4);
        int buf = src + 8 * n8;
        float *gathered = dsx_pf(mem, buf);
        for (i = 0; i < n_in_ch; i++)
            gathered[i] = pcm[i * nslots + k];
        if (path != DSX_PATH_BYPASS && dsx_ru32(mem, c + F80_OFF_SKIP_UP1) == 0) {
            int n = (int)dsx_ru32(mem, c + F80_OFF_N8);
            if (do_detail)
                t0 = f80_now();
            /* The low branch overwrites its output. Equal input histories
             * and new samples therefore suffice, even when the previous
             * contents of the output buffers differ. */
            float *low = dsx_pf(mem, dst + 4 * off_up);
            if (paired && k == 1 && !memcmp(mem + src, mem + src - F80_AUDIO_STRIDE,
                                             (128 + 2 * n) * sizeof(float))) {
                memcpy(low, mem + dst - F80_AUDIO_STRIDE + 4 * off_up,
                       up * 128 * sizeof(float));
            } else {
                dsee_upsample(dsx_pf(mem, (int)dsx_ru32(mem, c + F80_OFF_UP1_COEF)), n,
                              up, dsx_pf(mem, src), low, 0, 0);
            }
            if (do_detail)
                sec_up1 += f80_now() - t0;
        }
        if (do_detail)
            t0 = f80_now();
        float *coef = dsx_pf(mem, dsx_ru32(mem, c + F80_OFF_BQ_COEF));
        float gain = dsx_rf32(mem, c + F80_OFF_BQ_GAIN);
        if (paired) {
            filtered[k] = dsx_pf(mem, buf + 592);
            dsee_biquad_apply_gain(filtered[k], gathered, gain, 128);
            if (k == 1)
                dsee_biquad_df1_stereo(filtered[0], filtered[1], 128, coef,
                                       dsx_pf(mem, u + 8 - DSX_SLOT), dsx_pf(mem, u + 8));
        } else {
            dsee_biquad(coef, gain, dsx_pf(mem, buf + 592), gathered, dsx_pf(mem, u + 8),
                        (int)dsx_ru32(mem, c + F80_OFF_BQ_NSEC) << 7);
        }
        if (do_detail)
            sec_bq += f80_now() - t0;
        if (paired && k == 0)
            continue;
        for (int ch = paired ? 0 : k; ch <= k; ch++) {
            int slot = c + F80_SLOT_STAGE1 + ch * DSX_SLOT;
            int data = dsx_ru32(mem, slot) + 8 * n8;
            /* The 20-sample FIR history and the 128 filtered samples
             * are independent of the low branch's equality test. AGC
             * reads only these energies and shared parameters. */
            int fir = slot + 4 * (2 * n12 + 9);
            if (paired && ch == 1 && dsx_ru32(mem, c + 19300) < 5 &&
                !memcmp(mem + data + 512, mem + data - F80_AUDIO_STRIDE + 512,
                        148 * sizeof(float))) {
                memcpy(mem + slot + 16, mem + slot - DSX_SLOT + 16, 5 * sizeof(float));
                int table = (int)dsx_ru32(mem, slot + 4);
                memcpy(mem + table, mem + table - F80_AUDIO_STRIDE, F80_FIR_BYTES);
                memcpy(mem + fir, mem + fir - DSX_SLOT, 32 * sizeof(float));
                continue;
            }
            dsx_energy_f80(dsx_pf(mem, (int)dsx_ru32(mem, c + F80_OFF_ENERGY4_COEF)),
                           dsx_pf(mem, data + 512), dsx_pf(mem, slot + 16));
            dsx_agc_f80(mem, c, dsx_pf(mem, slot + 16),
                        dsx_pf(mem, (int)dsx_ru32(mem, slot + 4)));
            if (do_detail)
                t0 = f80_now();
            dsee_fir21(dsx_pf(mem, (int)dsx_ru32(mem, slot + 4)), 4,
                       dsx_pf(mem, data + 512),
                       dsx_pf(mem, fir));
            if (do_detail)
                sec_fir += f80_now() - t0;
        }
    }
    if (do_detail)
        t0 = f80_now();
    dsx_band_gain_f80(mem, c);
    dsx_input_decode(mem, c);
    if (do_detail)
        sec_misc += f80_now() - t0;
#if defined(__AVX__)
    float left[512];
    int zip = paired && n_out_ch == up * 128 &&
              ((uintptr_t)pcm + 2 * n_out_ch * sizeof(float) <= (uintptr_t)mem ||
               (uintptr_t)mem + dsee_mem_size() <= (uintptr_t)pcm);
#endif
    for (k = 0; k < nslots; k++) {
        int base = c + F80_SLOT_STAGE2 + k * DSX_SLOT;
        int src = (int)dsx_ru32(mem, base);
        if (path != DSX_PATH_COPY) {
            int s = 4 * up;
            int hdr = c + F80_OFF_UP2_HDR0 + 8 * k;
            float *y = dsx_pf(mem, src + 4 * off_low);
            int n = (int)dsx_ru32(mem, hdr + 4);
            int n2 = (int)dsx_ru32(mem, hdr + 20);
            if (do_detail)
                t0 = f80_now();
            dsee_upsample(dsx_pf(mem, (int)dsx_ru32(mem, hdr)), n, s,
                          dsx_pf(mem, base + 40), y, 1, 0);
            dsee_upsample(dsx_pf(mem, (int)dsx_ru32(mem, hdr + 16)), n2, s,
                          dsx_pf(mem, base + 280), y, 1, 0);
            if (do_detail)
                sec_up2 += f80_now() - t0;
        }
        /* In the allocated layout avoid two strided passes over PCM.
         * Save the left output before its history is shifted,
         * then interleave contiguous pairs as soon as the right is ready. */
#if defined(__AVX__)
        if (zip) {
            const float *v = dsx_pf(mem, src);
            if (k == 0) {
                memcpy(left, v, n_out_ch * sizeof(float));
            } else {
                for (i = 0; i < n_out_ch; i += 4) {
                    __m128 l = _mm_loadu_ps(left + i), r = _mm_loadu_ps(v + i);
                    _mm_storeu_ps(pcm + 2 * i, _mm_unpacklo_ps(l, r));
                    _mm_storeu_ps(pcm + 2 * i + 4, _mm_unpackhi_ps(l, r));
                }
            }
        } else
#endif
            for (i = 0; i < n_out_ch; i++)
                pcm[i * stride + k] = dsx_rf32(mem, src + 4 * i);
        if (gate != 2 && gate != 4)
            continue;
        {
            int p1 = (int)dsx_ru32(mem, base + 4);
            int hs = src + (up << 9);
            int ncopy =
                (dsx_ru32(mem, c + F80_OFF_SKIP_UP1) &&
                 dsx_ru32(mem, c + F80_OFF_HIST_FLAG))
                    ? off_up + 256
                    : off_up;
            dsx_copy_f(dsx_pf(mem, p1), dsx_pf(mem, p1 + 512), 2 * n8);
            dsx_copy_f(dsx_pf(mem, p1 + 8 * n8 + 512),
                       dsx_pf(mem, p1 + 8 * n8 + 1024), 20);
            dsx_copy_f(dsx_pf(mem, base + 40), dsx_pf(mem, base + 168),
                       2 * n12);
            dsx_copy_f(dsx_pf(mem, src), dsx_pf(mem, hs), ncopy);
        }
    }
    if (do_detail) {
        fprintf(stderr,
                "F80_DETAIL up1(S=up)=%.4fs biquad=%.4fs fir21=%.4fs "
                "up2(S=4up)=%.4fs gain+decode=%.4fs\n",
                sec_up1, sec_bq, sec_fir, sec_up2, sec_misc);
        fflush(stderr);
    }
}
