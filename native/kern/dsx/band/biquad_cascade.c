#include "band_frame.h"
#include "biquad_df1.h"
#include "mem_io.h"

/* Only reorder independent slots with the allocation from alloc_buffers.
 * Both gather/history pairs end before the energy and biquad tables. */
static int paired_layout(uint8_t *mem, int b, enum f76_stage stage)
{
    for (int ch = 0; ch < 2; ch++) {
        uint32_t u = f76_slot_ptrs(DSX_CTX, ch);
        uint32_t src = F76_AUDIO_BASE + ch * F76_AUDIO_STRIDE;
        if (dsx_ru32(mem, u) != src || dsx_ru32(mem, u + 4) != src + F76_GATHER_BYTES)
            return 0;
    }
    return dsx_ru32(mem, b) >= F76_AUDIO_END && dsx_ru32(mem, b + 12) == 1 &&
           dsx_ru32(mem, b + 8) == (stage == F76_POST_ENV ? 4 : 16) &&
           (stage != F76_ANALYSIS || dsx_ru32(mem, DSX_CTX + F76_OFF_ENERGY_COEF_A) >= F76_AUDIO_END);
}

static void analysis_energy(uint8_t *mem, int ch)
{
    uint32_t u = f76_slot_ptrs(DSX_CTX, ch);
    dsx_energy_tap22(mem, dsx_ru32(mem, DSX_CTX + F76_OFF_ENERGY_COEF_A),
                     dsx_ru32(mem, u + 4) + 672, u - F76_REL_ENERGY_OUT, 4);
}

void dsx_filter_slots(uint8_t *mem, int nslots, enum f76_stage stage)
{
    static const int block[] = {
        [F76_ANALYSIS] = F76_OFF_BQ_ANALYSIS, [F76_SIDE] = F76_OFF_BQ_SIDE,
        [F76_POST_ENV] = F76_OFF_BQ_POST_ENV, [F76_POST] = F76_OFF_BQ_ANALYSIS,
    };
    int b = DSX_CTX + block[stage];
    if (nslots < 1 || nslots > 2)
        return;
    int paired = nslots == 2 && paired_layout(mem, b, stage);
    float *dst[2], *state[2];
    for (int ch = 0; ch < nslots; ch++) {
        uint32_t u = f76_slot_ptrs(DSX_CTX, ch);
        uint32_t src = dsx_ru32(mem, u), hist = dsx_ru32(mem, u + 4);
        if (stage == F76_SIDE) {
            dst[ch] = dsx_F(mem, u - F76_REL_BQ_DST_SIDE);
            state[ch] = dsx_F(mem, u - F76_REL_ST_SIDE);
        } else if (stage == F76_POST_ENV) {
            src = u + 4 - F76_REL_BQ_SRC_POST;
            dst[ch] = dsx_F(mem, hist + 160);
            state[ch] = dsx_F(mem, u + 4 - F76_REL_ST_POST_ENV);
        } else {
            dst[ch] = dsx_F(mem, stage == F76_POST ? src : hist + 832);
            state[ch] = dsx_F(mem, u - (stage == F76_POST ? F76_REL_ST_POST : F76_REL_ST_ANAL));
        }
        int n = (int)(dsx_ru32(mem, b + 12) << 7);
        int secs = dsx_ru32(mem, b + 8) / 4;
        float *coef = dsx_F(mem, dsx_ru32(mem, b));
        dsee_biquad_apply_gain(dst[ch], dsx_F(mem, src), dsx_rf32(mem, b + 4), n);
        if (!paired) {
            for (int s = 0; s < secs; s++)
                dsee_biquad_df1_section(dst[ch], n, coef + 4 * s, state[ch] + 2 * s);
            if (stage == F76_ANALYSIS)
                analysis_energy(mem, ch);
        } else if (ch == 1) {
            if (stage == F76_POST) {
                dsee_biquad_df1_post(dst[0], dst[1], coef, state[0], state[1]);
                return;
            }
            for (int s = 0; s < secs; s++)
                dsee_biquad_df1_stereo(dst[0], dst[1], n, coef + 4 * s,
                                       state[0] + 2 * s, state[1] + 2 * s);
            if (stage == F76_ANALYSIS) {
                analysis_energy(mem, 0);
                analysis_energy(mem, 1);
            }
        }
    }
}

/* Both four-section cascades read the same gathered input, but have
 * independent gains, coefficients, outputs and histories. The first
 * shared consumer is downstream of both. */
void dsx_analysis_bank(uint8_t *mem, int nslots)
{
    int a = DSX_CTX + F76_OFF_BQ_ANALYSIS, b = DSX_CTX + F76_OFF_BQ_SIDE;
    if (nslots != 2 || !paired_layout(mem, a, F76_ANALYSIS) ||
        !paired_layout(mem, b, F76_SIDE)) {
        dsx_filter_slots(mem, nslots, F76_ANALYSIS);
        dsx_filter_slots(mem, nslots, F76_SIDE);
        return;
    }
    float *audio[4], *delays[4];
    for (int ch = 0; ch < 2; ch++) {
        uint32_t u = f76_slot_ptrs(DSX_CTX, ch);
        const float *src = dsx_F(mem, dsx_ru32(mem, u));
        audio[ch] = dsx_F(mem, dsx_ru32(mem, u + 4) + 832);
        audio[ch + 2] = dsx_F(mem, u - F76_REL_BQ_DST_SIDE);
        delays[ch] = dsx_F(mem, u - F76_REL_ST_ANAL);
        delays[ch + 2] = dsx_F(mem, u - F76_REL_ST_SIDE);
        dsee_biquad_apply_gain(audio[ch], src, dsx_rf32(mem, a + 4), 128);
        dsee_biquad_apply_gain(audio[ch + 2], src, dsx_rf32(mem, b + 4), 128);
    }
    const float *ca = dsx_F(mem, dsx_ru32(mem, a));
    const float *cb = dsx_F(mem, dsx_ru32(mem, b));
    dsee_biquad_df1_bank(audio, delays, ca, cb);
    analysis_energy(mem, 0);
    analysis_energy(mem, 1);
}
