#pragma once

/* Shared by F76 and F80. Coefficients and delay registers are binary32. */
void dsee_biquad_apply_gain(float *dst, const float *src, float gain, int n);
void dsee_biquad_df1_section(float *buf, int n, const float coef[4], float state[2]);
void dsee_biquad_df1_soft(float *buf, int n, const float coef[4], float state[2]);
/* The two audio blocks, two delay pairs and coefficient table must be disjoint. */
void dsee_biquad_df1_stereo(float *left, float *right, int n, const float c[4],
                             float ls[2], float rs[2]);
/* All four sections of the disjoint F76 analysis/side cascades. Lanes are
 * analysis L/R, side L/R. Each delay points at the start of its cascade. */
void dsee_biquad_df1_bank(float *const audio[4], float *const delays[4],
                           const float *analysis, const float *side);
/* Four-section F76 POST on disjoint stereo buffers (128 floats each),
 * coefficient table (16 floats) and delay lines (8 floats each). */
void dsee_biquad_df1_post(float *l, float *r, const float *c, float *ls, float *rs);
