#include <stdint.h>
#include <string.h>

#define EXPORT __declspec(dllexport)

EXPORT int dsee_heq_delays(int rate, int *delay)
{
    static const int table[][8] = {

        {32000, 67, 41, 29, 59, 43, 23, 4},
        {44100, 89, 53, 41, 83, 61, 37, 5},
        {48000, 97, 61, 43, 89, 67, 41, 6},
        {88200, 179, 113, 79, 163, 127, 73, 9},
        {96000, 193, 127, 89, 179, 131, 83, 10},
        {176400, 359, 223, 157, 331, 241, 149, 18},
        {192000, 389, 241, 173, 353, 269, 163, 20},
    };
    int i;
    for (i = 0; i < 7; i++) {
        if (table[i][0] == rate) {
            int k;
            for (k = 0; k < 7; k++)
                delay[k] = table[i][k + 1];
            return 0;
        }
    }
    return 1;
}

EXPORT int dsee_heq_gain(int bits, float *gain)
{
    uint32_t bits_f = 0;
    if (bits == 8)
        bits_f = 0x3B01F0C8u;
    else if (bits == 16)
        bits_f = 0x3701F0C8u;
    else if (bits == 20)
        bits_f = 0x34DCE65Au;
    else if (bits == 24)
        bits_f = 0x32E5F68Du;
    else if (bits == 32)
        bits_f = 0;
    else
        return 1;
    memcpy(gain, &bits_f, 4);
    return 0;
}

/* MC filter configuration (RVA 2CF7) maps the source codec to an HEQ
 * profile, not to the F76 codebook. Use the unquantized kb/s value here,
 * before the DSX header rounds it down to a multiple of four. */
EXPORT int dsee_heq_source_gain(int codec, int abr, int bits, float *gain)
{
    /* HEQ profile selection at RVA 12C0. Preserve the binary32 words. */
    static const int ceiling[] = {
        64, 80, 96, 112, 128, 132, 160, 192, 224, 256, 288, 320
    };
    static const uint32_t table[3][13] = {
        {0x3d0702da, 0x3d047cf7, 0x3d04233c, 0x3d01ebac, 0x3d01ebac,
         0x3d01ebac, 0x3d03c613, 0x3d01d011, 0x3d021cba, 0x3d01d334,
         0x3d0120f7, 0x3d00d655, 0x3d00d655},
        {0x3d07800c, 0x3d0313ba, 0x3d0266f4, 0x3d026c31, 0x3d01f5c9,
         0x3d01f5c9, 0x3d023fe7, 0x3d0232b9, 0x3d025153, 0x3d01f5b6,
         0x3d00cb55, 0x3d00cb55, 0x3d00cb55},
        {0x3d03e8fe, 0x3d02959b, 0x3d02959b, 0x3d0201ee, 0x3d0201ee,
         0x3d019809, 0x3d0198b3, 0x3d00ff99, 0x3d00ed25, 0x3d00ed25,
         0x3cff9f96, 0x3cff9f96, 0x3cfec0cc},
    };
    uint32_t word;
    if (codec == 16 || codec == 101)
        return dsee_heq_gain(bits, gain);
    if (abr < 0)
        return 1;
    if (abr == 0)
        abr = 128;
    if (codec == 5) {
        word = 0x3d00ed25; /* HE-AAC: fixed HEQ profile 9 */
    } else {
        int row = codec == 3 ? 0 : (codec == 0 || codec == 1) ? 2 : 1;
        int i = 0;
        while (i < 12 && abr > ceiling[i])
            i++;
        word = table[row][i];
    }
    memcpy(gain, &word, sizeof word);
    return 0;
}
