/* Reference renderer for the eseq port: drives one MONO2K track directly. Scratch tool, not shipped. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include "m2k_core.c"

static void dump_kit(const char *name, int cat, int m, int root, const uint8_t *kit, const char *what, int last)
{
    printf("  {\"name\": \"%s\", \"cat\": %d, \"machine\": %d, \"root\": %d, \"what\": \"%s\", \"kit\": [", name, cat, m, root, what);
    for (int i = 0; i < P_COUNT; i++) printf("%d%s", kit[i], i + 1 < P_COUNT ? "," : "");
    printf("]}%s\n", last ? "" : ",");
}

int main(int argc, char **argv)
{
    m2k_init(2000);
    if (argc > 1 && !strcmp(argv[1], "--dump")) {
        printf("{\"p_count\": %d, \"lib\": [\n", P_COUNT);
        for (int i = 0; i < LIB_N; i++) {
            m2k_sound_t sd; lib_sound(i, &sd);
            char nm[9] = {0}; memcpy(nm, LIB[i].name, 8);
            dump_kit(nm, LIB[i].cat, sd.machine, LIB[i].root, sd.kit, LIB[i].what, i + 1 == LIB_N);
        }
        printf("], \"init\": [\n");
        for (int m = 0; m < M_COUNT; m++) { kit_init(&pat_tmp, 0, m); dump_kit(MI[m].name, 0, m, MACH_INIT[m].home, pat_tmp.kit[0], "", m + 1 == M_COUNT); }
        printf("], \"blank\": [\n");
        for (int m = 0; m < M_COUNT; m++) { kit_default(&pat_tmp, 0, m); dump_kit(MI[m].name, 0, m, 60, pat_tmp.kit[0], "", m + 1 == M_COUNT); }
        printf("]}\n");
        return 0;
    }
    if (argc < 7) { fprintf(stderr, "ref OUT.f32 machine note seconds gate_seconds key(0|1) [init] [idx=val ...]\n"); return 1; }
    int m = atoi(argv[2]), note = atoi(argv[3]);
    double secs = atof(argv[4]), gsecs = atof(argv[5]);
    int key = atoi(argv[6]);
    m2k_pattern_t *p = PAT(cur_pat);
    kit_default(p, 0, m);
    int a = 7;
    if (argc > a && !strcmp(argv[a], "init")) { kit_init(p, 0, m); a++; }
    int retrig = -1;
    for (; a < argc; a++) {
        int i, v;
        if (sscanf(argv[a], "retrig=%d", &v) == 1) { retrig = v; continue; }
        if (sscanf(argv[a], "%d=%d", &i, &v) == 2) p->kit[0][i] = (uint8_t)v;
    }
    p->glob[G_TMPO] = 120 - 30;
    hold_bpm = 120;
    for (int t = 0; t < M2K_TRACKS; t++) rmach[t] = p->machine[t];
    rmach[0] = (uint8_t)m;
    m_cpy(trk[0].eff, p->kit[0], P_COUNT);
    m_set(trk[0].mod, 0, sizeof trk[0].mod);
    for (int l = 0; l < 3; l++) p->kit[0][P_LFO + 8 * l + L_TRCK] = trck_enc(0);
    bpm10 = 1200;
    sps_q8 = 1411200;                 /* 120 BPM */
    int blocks = (int)(secs * M2K_SR / M2K_SUB), gblocks = (int)(gsecs * M2K_SR / M2K_SUB);
    FILE *f = fopen(argv[1], "wb");
    voice_on(0, note, 100, 0);
    if (!key) trk[0].gate_left = gblocks;
    for (int b = 0; b < blocks; b++) {
        int32_t L[M2K_SUB] = {0}, R[M2K_SUB] = {0}, ds[M2K_SUB] = {0}, rs[M2K_SUB] = {0};
        if (key && b == gblocks) voice_off(0);
        if (b == retrig) { voice_on(0, note, 100, 0); if (!key) trk[0].gate_left = gblocks; }
        m_cpy(trk[0].eff, p->kit[0], P_COUNT);
        lfo_block(0);
        mod_apply();
        track_block(0, L, R, ds, rs);
        delay_block(0, ds, L, R);
        for (int i = 0; i < M2K_SUB; i++) { float o[2] = {L[i] / 32768.0f, R[i] / 32768.0f}; fwrite(o, sizeof o, 1, f); }
    }
    fclose(f);
    return 0;
}
