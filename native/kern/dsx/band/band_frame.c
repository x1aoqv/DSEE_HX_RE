#include "band_frame.h"
#include "dsx.h"
#include "mem_io.h"

/*
 * One hop, one pipeline. Channel slots are disjoint except envelope_ms and
 * band_gain8/synth (shared meta/coefs) — those stay serial.
 *
 * Offline file path: one or two slots, independent IIRs run across slots and branches.
 *
 * n_in_ch / n_out_ch: samples per channel this hop.
 * wb_f32_off: writeback start index into the work buffer (normally 0).
 */
__declspec(dllexport) void dsee_f76_frame(uint8_t *mem, float *pcm, int n_in_ch,
                                          int n_out_ch, int wb_f32_off)
{
    uint8_t *ctx = mem + DSX_CTX;
    int nslots = (int)*(uint32_t *)(mem + DSX_OFF_NSLOTS);
    int ch;
    int path = (int)*(uint32_t *)(ctx + DSX_OFF_PATH_MODE);
    uint32_t cbase = f76_cbase();

    *(uint32_t *)(ctx + F76_OFF_LEVEL_MIRROR) =
        *(uint32_t *)(mem + DSX_OFF_LEVEL);

    for (ch = 0; ch < nslots; ch++) {
        uint32_t u = f76_slot_ptrs(cbase, ch);
        dsx_gather(pcm, dsx_F(mem, *(uint32_t *)(mem + u)), n_in_ch, ch,
                   nslots);
        dsx_clear_f(dsx_F(mem, *(uint32_t *)(mem + u) + 4 * n_in_ch),
                    128 - n_in_ch);
    }

    if (path != DSX_PATH_BYPASS) {
        dsx_analysis_bank(mem, nslots);

        {
            const uint32_t offsets[2] = {cbase + F76_OFF_ENV_BUF0,
                                         cbase + F76_OFF_ENV_BUF1};
            dsx_envelope_ms(
                mem, nslots, n_in_ch, cbase + F76_OFF_ENV_COEF,
                cbase + F76_OFF_ENV_STATE,
                *(float *)(mem + cbase + F76_OFF_ENV_LOUDNESS), offsets,
                offsets);
        }

        dsx_filter_slots(mem, nslots, F76_POST_ENV);

        for (ch = 0; ch < nslots; ch++) {
            uint32_t slot = f76_slot_base(cbase, ch);
            uint32_t hist = slot + F76_SLOT_HIST_TAIL;
            int n;
            for (n = 0; n < 7; n++) {
                dsx_copy_f(dsx_F(mem, hist + 20), dsx_F(mem, hist), 5);
                hist -= 20;
            }
            dsx_energy_tap22(
                mem, *(uint32_t *)(mem + cbase + F76_OFF_ENERGY_COEF_B),
                *(uint32_t *)(mem + slot + F76_SLOT_PTRS2),
                slot + F76_SLOT_ENERGY_OUT_B, 5);
        }

        /* Shared gain and FIR coefficients must be consumed in slot order. */
        for (ch = 0; ch < nslots; ch++) {
            uint32_t u2 = f76_slot_ptrs2(cbase, ch);
            dsx_band_gain8(mem, f76_slot_base(cbase, ch),
                           cbase + F76_OFF_GAIN_META, cbase + F76_OFF_ENERGY_COEF_B,
                           (int)*(uint32_t *)(mem + cbase + F76_OFF_GAIN_FLAG),
                           cbase);
            dsx_synth_fir22(mem, *(uint32_t *)(mem + cbase + F76_OFF_SYNTH_COEF_PTR),
                            cbase + F76_OFF_GAIN_META,
                            *(uint32_t *)(mem + u2),
                            *(uint32_t *)(mem + u2 - 4));
        }
    }

    dsx_filter_slots(mem, nslots, F76_POST);

    for (ch = 0; ch < nslots; ch++) {
        uint32_t work = f76_slot_work(cbase, ch);
        uint32_t buf = *(uint32_t *)(mem + work + F76_WORK_BUF_PTR);
        int i;
        float *d = dsx_F(mem, buf);
        const float *s = dsx_F(mem, work - 4);
        if (path == DSX_PATH_COPY) {
            for (i = 0; i < 128; i++)
                d[i] = s[i];
        } else if (path != DSX_PATH_BYPASS) {
            for (i = 0; i < 128; i++)
                d[i] = x87_add(s[i], d[i]);
        }

        dsx_writeback(dsx_F(mem, buf + 4 * wb_f32_off), pcm, n_out_ch,
                      (int)*(uint32_t *)(mem + DSX_OFF_GATE), ch, nslots);

        dsx_copy_f(dsx_F(mem, work - 4), dsx_F(mem, work + 508), 26);
        {
            uint32_t hist = *(uint32_t *)(mem + work + F76_WORK_HIST_A);
            dsx_copy_f(dsx_F(mem, hist), dsx_F(mem, hist + 512), 40);
            dsx_copy_f(dsx_F(mem, hist + 672), dsx_F(mem, hist + 1184), 40);
        }
    }
}
