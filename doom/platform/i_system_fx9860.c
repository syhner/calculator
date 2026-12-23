/* i_system_fx9860.c — Casio fx-9860GII (SH7305) platform backend for DOOM.
 *
 * Targets BOTH:
 * - Physical Casio fx-9860GII (OS 02.09.0201) & real-ROM emulation
 * - No-ROM HLE mode in the web emulator
 *
 * Visual & Hardware Design:
 * - Universal Casio VRAM + Bdisp_PutDisp_DD (0x0135 / 0x0028) for T6K11 + ML9801
 * - Direct SH7305 KEYSC matrix (0xA44B0000..0xA44B000B) for multi-key gameplay
 * - Direct SH7305 RTC R64CNT (0xA413FEC0, 128 Hz) for 35 Hz Doom game ticks
 * - Razor-sharp native 128x64 Title Screen, Calculator Menus, Intermission & Automap
 * - Black-preserving gamma tone mapping + 2x2 box downsampling + 3 render modes (F5):
 *     0: ATKINSON  (default — clean Macintosh/Playdate-style 1-bit error diffusion)
 *     1: SHARP     (high-contrast 2x2 dither + 1px dark silhouette edges)
 *     2: GRAY4     (4-shade temporal grayscale for real LCD & emulator Grayscale mode)
 * - Crisp 8-pixel bottom mini-HUD (HP / AR / AM / Keys, toggle F6)
 */

#include <stdarg.h>
#include <stdint.h>
#include <string.h>
#include <stdio.h>

#include "doomdef.h"
#include "doomstat.h"
#include "d_event.h"
#include "d_main.h"
#include "m_menu.h"
#include "i_system_e32.h"
#include "global_data.h"
#include "loopy_time.h"

/* Casio OS / HLE syscall thunks defined in crt0.s */
extern uint8_t *casio_get_vram(void);
extern void casio_put_disp_dd(void);
extern void casio_clr_vram(void);

/* SH7305 hardware registers */
#define KEYSC_DATA ((volatile const uint16_t *)0xA44B0000u)
#define RTC_R64CNT (*(volatile const uint8_t *)0xA413FEC0u)

/* Global quit flag checked by D_DoomLoop so MENU exits cleanly to Casio OS */
volatile int g_doom_quit = 0;

/* Doom 120x160x16bpp (pixel-doubled 240x160 8bpp) backbuffer in upper RAM */
static unsigned short s_backbuffer[SCREENWIDTH * SCREENHEIGHT]
    __attribute__((aligned(16)));

/* Semantic 1-bit Clear-3D tag buffer (128x120 = 15 KiB) populated by r_hotpath.c */
#define FX_TAG_CEIL    0x00u
#define FX_TAG_FLOOR   0x01u
#define FX_TAG_WALL    0x10u
#define FX_TAG_DOOR    0x18u
#define FX_TAG_EDGE    0x20u
#define FX_TAG_SPRITE  0x40u
#define FX_TAG_WEAPON  0x80u

static uint8_t s_fx_tag[128][120];
uint8_t g_fx_clear_mode = 1; /* 1 = Clear 3D architectural mode (default), 0 = Textured/Gray4 */
uint8_t g_fx_tag_pass = 0;

/* Downsampled 128x64 buffers for 2x2 box filtering & Clear-3D blitting */
static uint8_t s_luma_buf[64][128];
static uint8_t s_smooth_buf[64][128];

static uint8_t *s_vram = NULL;
static uint8_t s_luma[256];
static uint8_t s_render_mode = 0; /* 0 = Clear 3D, 1 = Textured 2x2, 2 = Grayscale (4-phase) */

void fx_tag_begin_frame(void)
{
    memset(s_fx_tag, FX_TAG_CEIL, sizeof(s_fx_tag));
}

void fx_tag_wall_col(int x, int yl, int yh, uint8_t fill_tag, int is_vert_edge)
{
    if ((unsigned)x >= 120u) return;
    if (yl < 0) yl = 0;
    if (yh > 127) yh = 127;
    if (yl > yh) return;

    if (is_vert_edge) {
        for (int y = yl; y <= yh; y++) {
            s_fx_tag[y][x] = FX_TAG_EDGE;
        }
        return;
    }

    for (int y = yl; y <= yh; y++) {
        s_fx_tag[y][x] = fill_tag;
    }
    /* Mark 2px top & bottom architectural edges so 128->56 downsampling never drops a line */
    s_fx_tag[yl][x] = FX_TAG_EDGE;
    if (yl + 1 <= yh) s_fx_tag[yl + 1][x] = FX_TAG_EDGE;
    s_fx_tag[yh][x] = FX_TAG_EDGE;
    if (yh - 1 >= yl) s_fx_tag[yh - 1][x] = FX_TAG_EDGE;
}

void fx_tag_plane_col(int x, int yl, int yh, uint8_t tag)
{
    if ((unsigned)x >= 120u) return;
    if (yl < 0) yl = 0;
    if (yh > 127) yh = 127;
    for (int y = yl; y <= yh; y++) {
        if (s_fx_tag[y][x] == FX_TAG_CEIL) {
            s_fx_tag[y][x] = tag;
        }
    }
}

void fx_tag_masked_col(int x, int yl, int yh, uint8_t tag)
{
    if ((unsigned)x >= 120u) return;
    if (yl < 0) yl = 0;
    if (yh > 127) yh = 127;
    for (int y = yl; y <= yh; y++) {
        s_fx_tag[y][x] = tag;
    }
}
static uint8_t s_mini_hud = 1;    /* 1 = sharp bottom 8px mini-HUD in gameplay */
static uint8_t s_frame_phase = 0;
static uint32_t s_toast_until_ms = 0;
static char s_toast_text[20];

/* RTC 128 Hz wrap-safe accumulator */
static uint8_t s_last_r64 = 0;
static uint32_t s_ticks_128 = 0;

static void update_rtc_ticks(void)
{
    uint8_t now = RTC_R64CNT & 0x7Fu;
    uint8_t delta = (now - s_last_r64) & 0x7Fu;
    s_last_r64 = now;
    s_ticks_128 += delta;
}

uint32_t fx_get_ms(void)
{
    update_rtc_ticks();
    return (s_ticks_128 * 1000u) >> 7;
}

int I_GetTime_FX9860(void)
{
    update_rtc_ticks();
    return (int)((s_ticks_128 * 35u) >> 7);
}

/* 2x2 clean ordered 5-shade dither thresholds (zero temporal shimmer when moving) */
static const uint8_t s_bayer2[2][2] = {
    {  48, 160 },
    { 212, 108 },
};

/* Interleaved 4-phase temporal grayscale thresholds (matches 4-frame LCD blender 1:1,
 * giving 5 flicker-free shades in web Grayscale mode and high-rate blending on real LCD) */
static const uint8_t s_gray_thresh[4] = { 51, 153, 102, 204 };

/* Crisp 3x5 bitmap font covering digits, A-Z, and UI punctuation */
static const uint8_t s_font3x5_digits[10][5] = {
    { 7, 5, 5, 5, 7 }, /* 0 */
    { 2, 6, 2, 2, 7 }, /* 1 */
    { 7, 1, 7, 4, 7 }, /* 2 */
    { 7, 1, 7, 1, 7 }, /* 3 */
    { 5, 5, 7, 1, 1 }, /* 4 */
    { 7, 4, 7, 1, 7 }, /* 5 */
    { 7, 4, 7, 5, 7 }, /* 6 */
    { 7, 1, 2, 2, 2 }, /* 7 */
    { 7, 5, 7, 5, 7 }, /* 8 */
    { 7, 5, 7, 1, 7 }, /* 9 */
};

static const uint8_t s_font3x5_alpha[26][5] = {
    { 2, 5, 7, 5, 5 }, /* A */
    { 6, 5, 6, 5, 6 }, /* B */
    { 7, 4, 4, 4, 7 }, /* C */
    { 6, 5, 5, 5, 6 }, /* D */
    { 7, 4, 6, 4, 7 }, /* E */
    { 7, 4, 6, 4, 4 }, /* F */
    { 7, 4, 5, 5, 7 }, /* G */
    { 5, 5, 7, 5, 5 }, /* H */
    { 7, 2, 2, 2, 7 }, /* I */
    { 1, 1, 1, 5, 7 }, /* J */
    { 5, 5, 6, 5, 5 }, /* K */
    { 4, 4, 4, 4, 7 }, /* L */
    { 5, 7, 7, 5, 5 }, /* M */
    { 5, 7, 7, 7, 5 }, /* N */
    { 7, 5, 5, 5, 7 }, /* O */
    { 7, 5, 7, 4, 4 }, /* P */
    { 7, 5, 5, 7, 3 }, /* Q */
    { 6, 5, 6, 5, 5 }, /* R */
    { 7, 4, 7, 1, 7 }, /* S */
    { 7, 2, 2, 2, 2 }, /* T */
    { 5, 5, 5, 5, 7 }, /* U */
    { 5, 5, 5, 5, 2 }, /* V */
    { 5, 5, 7, 7, 5 }, /* W */
    { 5, 5, 2, 5, 5 }, /* X */
    { 5, 5, 2, 2, 2 }, /* Y */
    { 7, 1, 2, 4, 7 }, /* Z */
};

static const uint8_t *lookup_glyph3x5(char ch)
{
    static const uint8_t g_pct[5]   = { 5, 1, 2, 4, 5 };
    static const uint8_t g_dash[5]  = { 0, 0, 7, 0, 0 };
    static const uint8_t g_colon[5] = { 0, 2, 0, 2, 0 };
    static const uint8_t g_dot[5]   = { 0, 0, 0, 0, 2 };
    static const uint8_t g_slash[5] = { 1, 1, 2, 4, 4 };
    static const uint8_t g_excl[5]  = { 2, 2, 2, 0, 2 };
    static const uint8_t g_qmark[5] = { 7, 1, 3, 0, 2 };
    static const uint8_t g_gt[5]    = { 4, 2, 1, 2, 4 };
    static const uint8_t g_lt[5]    = { 1, 2, 4, 2, 1 };
    static const uint8_t g_plus[5]  = { 0, 2, 7, 2, 0 };
    static const uint8_t g_lp[5]    = { 2, 4, 4, 4, 2 };
    static const uint8_t g_rp[5]    = { 2, 1, 1, 1, 2 };
    static const uint8_t g_apos[5]  = { 2, 2, 0, 0, 0 };
    static const uint8_t g_sp[5]    = { 0, 0, 0, 0, 0 };

    if (ch >= '0' && ch <= '9') return s_font3x5_digits[ch - '0'];
    if (ch >= 'a' && ch <= 'z') ch = (char)(ch - ('a' - 'A'));
    if (ch >= 'A' && ch <= 'Z') return s_font3x5_alpha[ch - 'A'];
    switch (ch) {
        case '%': return g_pct;
        case '-': return g_dash;
        case ':': return g_colon;
        case '.': return g_dot;
        case '/': return g_slash;
        case '!': return g_excl;
        case '?': return g_qmark;
        case '>': return g_gt;
        case '<': return g_lt;
        case '+': return g_plus;
        case '(': return g_lp;
        case ')': return g_rp;
        case '\'': return g_apos;
        default:  return g_sp;
    }
}

static inline void vram_set_pixel(uint8_t *vram, int x, int y, int dark)
{
    if ((unsigned)x >= 128u || (unsigned)y >= 64u) return;
    uint8_t mask = (uint8_t)(0x80u >> (x & 7));
    uint8_t *cell = &vram[(y << 4) + (x >> 3)];
    if (dark) *cell |= mask;
    else *cell &= (uint8_t)~mask;
}

static void vram_fill_rect(uint8_t *vram, int x0, int y0, int w, int h, int dark)
{
    for (int y = y0; y < y0 + h; y++) {
        if ((unsigned)y >= 64u) continue;
        for (int x = x0; x < x0 + w; x++) {
            vram_set_pixel(vram, x, y, dark);
        }
    }
}

static void vram_draw_box(uint8_t *vram, int x0, int y0, int w, int h, int dark)
{
    for (int x = x0; x < x0 + w; x++) {
        vram_set_pixel(vram, x, y0, dark);
        vram_set_pixel(vram, x, y0 + h - 1, dark);
    }
    for (int y = y0; y < y0 + h; y++) {
        vram_set_pixel(vram, x0, y, dark);
        vram_set_pixel(vram, x0 + w - 1, y, dark);
    }
}

static void draw_mini_text(uint8_t *vram, int x, int y, const char *s, int invert)
{
    while (*s && x < 126) {
        const uint8_t *g = lookup_glyph3x5(*s++);
        for (int row = 0; row < 5; row++) {
            uint8_t bits = g[row];
            for (int col = 0; col < 3; col++) {
                int on = (bits >> (2 - col)) & 1;
                vram_set_pixel(vram, x + col, y + row, invert ? !on : on);
            }
        }
        x += 4;
    }
}

static void draw_centered_text(uint8_t *vram, int y, const char *s, int invert)
{
    int len = (int)strlen(s);
    int w = len > 0 ? len * 4 - 1 : 0;
    int x = (128 - w) / 2;
    if (x < 0) x = 0;
    draw_mini_text(vram, x, y, s, invert);
}

/* Iconic 1993 DOOM-silhouette title banner (30x16 source scaled 2x -> 60x32 or 3x2 -> 90x32) */
static void draw_doom_logo(uint8_t *vram, int ox, int oy, int sx, int sy)
{
    static const char *const logo[16] = {
        "######...####...####..##...###",
        ".######.######.######.###.###.",
        ".##..##.##..##.##..##.###.###.",
        ".##..##.##..##.##..##.#######.",
        ".##..##.##..##.##..##.#######.",
        ".##..##.##..##.##..##.##.#.##.",
        ".##..##.##..##.##..##.##.#.##.",
        ".##..##.##..##.##..##.##.#.##.",
        ".##..##.##..##.##..##.##...##.",
        ".##.###.##..##.##..##.##...##.",
        ".######.##..##.##..##.##...##.",
        ".#####..######.######.##..###.",
        ".####....####...####..##.####.",
        ".###......##.....##...#...###.",
        ".##........................##.",
        ".#..........................#.",
    };
    for (int r = 0; r < 16; r++) {
        for (int c = 0; logo[r][c]; c++) {
            if (logo[r][c] == '#') {
                vram_fill_rect(vram, ox + c * sx, oy + r * sy, sx, sy, 1);
            }
        }
    }
}

/* Precomputed X/Y lookup tables for fast 240x160 -> 128x64 downsampling */
static uint8_t s_xlut[128];
static uint8_t s_ylut_full[64];
static uint8_t s_ylut_hud[56];
static uint16_t s_prev_buttons = 0;

static uint16_t poll_calc_buttons(void);

static void show_toast(const char *msg)
{
    strncpy(s_toast_text, msg, sizeof(s_toast_text) - 1);
    s_toast_text[sizeof(s_toast_text) - 1] = '\0';
    s_toast_until_ms = fx_get_ms() + 1200u;
}

void I_InitScreen_e32(void)
{
    s_vram = casio_get_vram();
    if (!s_vram) {
        s_vram = (uint8_t *)0x88070000u;
    }
    casio_clr_vram();

    s_last_r64 = RTC_R64CNT & 0x7Fu;
    s_ticks_128 = 0;
    g_doom_quit = 0;
    s_toast_until_ms = 0;
    /* Seed held buttons so holding EXE to launch the add-in doesn't fire a phantom press */
    s_prev_buttons = poll_calc_buttons();

    for (int x = 0; x < 128; x++) {
        /* Map 0..127 across 240 source bytes (0..238) */
        int sx = (x * (SCREENWIDTH * 2)) / 128;
        if (sx > SCREENWIDTH * 2 - 2) sx = SCREENWIDTH * 2 - 2;
        s_xlut[x] = (uint8_t)sx;
    }
    for (int y = 0; y < 64; y++) {
        int sy = (y * SCREENHEIGHT) / 64;
        if (sy > SCREENHEIGHT - 2) sy = SCREENHEIGHT - 2;
        s_ylut_full[y] = (uint8_t)sy;
    }
    for (int y = 0; y < 56; y++) {
        int sy = (y * (SCREENHEIGHT - ST_SCALED_HEIGHT)) / 56;
        if (sy > SCREENHEIGHT - ST_SCALED_HEIGHT - 2) sy = SCREENHEIGHT - ST_SCALED_HEIGHT - 2;
        s_ylut_hud[y] = (uint8_t)sy;
    }

    for (int i = 0; i < 256; i++) {
        s_luma[i] = (uint8_t)i;
    }

    /* Show instant crisp loading splash while WAD/textures/sprites initialize */
    memset(s_vram, 0, 1024);
    vram_draw_box(s_vram, 2, 2, 124, 60, 1);
    draw_doom_logo(s_vram, 34, 6, 2, 2);
    draw_centered_text(s_vram, 42, "LOADING E1M1...", 0);
    draw_centered_text(s_vram, 51, "CASIO FX-9860GII", 0);
    casio_put_disp_dd();
}

void I_CreateBackBuffer_e32(void)
{
    memset(s_backbuffer, 0, sizeof(s_backbuffer));
}

int I_GetVideoWidth_e32(void)  { return SCREENWIDTH; }
int I_GetVideoHeight_e32(void) { return SCREENHEIGHT; }

unsigned short *I_GetBackBuffer(void)  { return s_backbuffer; }
unsigned short *I_GetFrontBuffer(void) { return s_backbuffer; }

void I_SetPallete_e32(const byte *pallete)
{
    if (!pallete) return;

    /* Perceptual luminance blended with max(R,G,B) so saturated blues/reds stay legible,
     * mapped through a black-preserving bright exposure curve:
     * - y <= 10  -> 0   (pure black shadows stay solid black — NO white dither dots!)
     * - y >= 150 -> 255 (bright walls/sky/highlights stay crisp open paper)
     * - smooth double-concave gamma in between so corridors, enemies & weapon pop cleanly. */
    for (int i = 0; i < 256; i++) {
        uint32_t r = pallete[i * 3 + 0];
        uint32_t g = pallete[i * 3 + 1];
        uint32_t b = pallete[i * 3 + 2];
        uint32_t y = (r * 77u + g * 150u + b * 29u) >> 8;
        uint32_t mx = r > g ? (r > b ? r : b) : (g > b ? g : b);
        y = (y * 3u + mx) >> 2;

        if (y <= 10u) {
            s_luma[i] = 0u;
        } else if (y >= 150u) {
            s_luma[i] = 255u;
        } else {
            uint32_t t = ((y - 10u) * 255u) / 140u;
            uint32_t v = t + ((t * (255u - t)) >> 8);
            v = v + ((v * (255u - v)) >> 9);
            if (v > 255u) v = 255u;
            s_luma[i] = (uint8_t)v;
        }
    }
}

/* ---- Crisp Native 128x64 Title Screen, Menus & Intermission ---- */

static void draw_native_title(uint8_t *vram)
{
    memset(vram, 0, 1024);
    vram_draw_box(vram, 0, 0, 128, 64, 1);

    /* Iconic 1993 DOOM-silhouette banner (90x32 centered at x=19, y=3) */
    draw_doom_logo(vram, 19, 3, 3, 2);

    /* High-contrast "PRESS EXE TO PLAY" action pill */
    vram_fill_rect(vram, 18, 37, 92, 9, 1);
    draw_centered_text(vram, 39, "PRESS EXE TO PLAY", 1);

    /* Concise 2-line controls footer */
    draw_centered_text(vram, 49, "SHIFT:FIRE  EXE:USE", 0);
    draw_centered_text(vram, 56, "F5:MODE F6:HUD MENU:QT", 0);
}

static const char *map_menu_item_label(const menu_t *menu, int idx, char *buf, size_t bufsz)
{
    const char *nm = menu->menuitems[idx].name;
    if (strcmp(nm, "M_NGAME") == 0)  return "NEW GAME";
    if (strcmp(nm, "M_OPTION") == 0) return "OPTIONS";
    if (strcmp(nm, "M_LOADG") == 0)  return "LOAD GAME";
    if (strcmp(nm, "M_SAVEG") == 0)  return "SAVE GAME";
    if (strcmp(nm, "M_EPI1") == 0)   return "E1: OUTPOST (E1M1)";
    if (strcmp(nm, "M_EPI2") == 0)   return "E2: (E1M1 ONLY)";
    if (strcmp(nm, "M_EPI3") == 0)   return "E3: (E1M1 ONLY)";
    if (strcmp(nm, "M_EPI4") == 0)   return "E4: (E1M1 ONLY)";
    if (strcmp(nm, "M_JKILL") == 0)  return "I'M TOO YOUNG";
    if (strcmp(nm, "M_ROUGH") == 0)  return "HEY NOT TOO ROUGH";
    if (strcmp(nm, "M_HURT") == 0)   return "HURT ME PLENTY";
    if (strcmp(nm, "M_ULTRA") == 0)  return "ULTRA-VIOLENCE";
    if (strcmp(nm, "M_NMARE") == 0)  return "NIGHTMARE!";
    if (strcmp(nm, "M_ENDGAM") == 0) return "END GAME";
    if (strcmp(nm, "M_MESSG") == 0) {
        snprintf(buf, bufsz, "MESSAGES: %s", _g->showMessages ? "ON" : "OFF");
        return buf;
    }
    if (strcmp(nm, "M_DETAIL") == 0) {
        snprintf(buf, bufsz, "DETAIL: %s", _g->highDetail ? "HIGH" : "LOW");
        return buf;
    }
    if (strcmp(nm, "M_SVOL") == 0)   return "SOUND VOLUME";
    if (strcmp(nm, "M_SFXVOL") == 0) {
        snprintf(buf, bufsz, "SFX VOL: %d", _g->snd_SfxVolume);
        return buf;
    }
    if (strcmp(nm, "M_MUSVOL") == 0) {
        snprintf(buf, bufsz, "MUSIC VOL: %d", _g->snd_MusicVolume);
        return buf;
    }
    /* Empty-name items in OptionsMenu (indices 2=alwaysRun, 4=gamma) or Load/Save slots */
    if (menu->numitems == 6 && strcmp(menu->menuitems[0].name, "M_ENDGAM") == 0) {
        if (idx == 2) {
            snprintf(buf, bufsz, "ALWAYS RUN: %s", _g->alwaysRun ? "ON" : "OFF");
            return buf;
        }
        if (idx == 4) {
            snprintf(buf, bufsz, "GAMMA: %u", _g->gamma);
            return buf;
        }
    }
    if (menu->numitems == 8 && nm[0] == '\0') {
        snprintf(buf, bufsz, "SLOT %d", idx + 1);
        return buf;
    }
    return nm[0] ? nm : "-";
}

static const char *infer_menu_title(const menu_t *menu)
{
    if (!menu || menu->numitems <= 0) return "DOOM";
    const char *first = menu->menuitems[0].name;
    if (strcmp(first, "M_NGAME") == 0)  return "DOOM MAIN MENU";
    if (strcmp(first, "M_EPI1") == 0)   return "SELECT EPISODE";
    if (strcmp(first, "M_JKILL") == 0)  return "SELECT SKILL";
    if (strcmp(first, "M_ENDGAM") == 0) return "OPTIONS";
    if (strcmp(first, "M_SFXVOL") == 0) return "SOUND VOLUME";
    if (menu->numitems == 8)            return "SAVE / LOAD";
    return "DOOM MENU";
}

static void draw_native_menu(uint8_t *vram)
{
    memset(vram, 0, 1024);

    if (_g->messageToPrint && _g->messageString) {
        vram_fill_rect(vram, 0, 0, 128, 9, 1);
        draw_centered_text(vram, 2, "DOOM", 1);
        vram_draw_box(vram, 0, 9, 128, 55, 1);

        int y = 14;
        const char *p = _g->messageString;
        while (*p && y < 50) {
            char line[30];
            int n = 0;
            while (*p && *p != '\n' && n < 29) line[n++] = *p++;
            if (*p == '\n') p++;
            line[n] = '\0';
            if (n > 0) draw_centered_text(vram, y, line, 0);
            y += 7;
        }
        draw_centered_text(vram, 55, _g->messageNeedsInput ? "EXE:YES  EXIT:NO" : "PRESS EXE", 0);
        return;
    }

    const menu_t *menu = _g->currentMenu;
    if (!menu) {
        draw_native_title(vram);
        return;
    }

    /* Solid dark header bar */
    vram_fill_rect(vram, 0, 0, 128, 9, 1);
    draw_centered_text(vram, 2, infer_menu_title(menu), 1);

    /* Visible list (up to 6 selectable rows at y=11..52) */
    int visible = 0;
    int indices[8];
    for (int i = 0; i < menu->numitems && visible < 8; i++) {
        if (menu->menuitems[i].status >= 0) {
            indices[visible++] = i;
        }
    }

    int sel_pos = 0;
    for (int k = 0; k < visible; k++) {
        if (indices[k] == _g->itemOn) {
            sel_pos = k;
            break;
        }
    }

    int max_rows = 6;
    int start = 0;
    if (visible > max_rows) {
        start = sel_pos - 2;
        if (start < 0) start = 0;
        if (start > visible - max_rows) start = visible - max_rows;
    }

    for (int r = 0; r < max_rows && (start + r) < visible; r++) {
        int idx = indices[start + r];
        int selected = (idx == _g->itemOn);
        int y = 11 + r * 7;
        char tmp[32];
        const char *label = map_menu_item_label(menu, idx, tmp, sizeof(tmp));

        if (selected) {
            vram_fill_rect(vram, 2, y, 124, 7, 1);
            draw_mini_text(vram, 5, y + 1, ">", 1);
            draw_mini_text(vram, 11, y + 1, label, 1);
        } else {
            draw_mini_text(vram, 11, y + 1, label, 0);
        }
    }

    /* Crisp footer separator + controls */
    vram_fill_rect(vram, 0, 55, 128, 1, 1);
    draw_centered_text(vram, 57, "EXE:OK EXIT:BK MENU:QT", 0);
}

static void draw_native_intermission(uint8_t *vram)
{
    memset(vram, 0, 1024);
    vram_fill_rect(vram, 0, 0, 128, 9, 1);
    draw_centered_text(vram, 2, "E1M1 COMPLETE!", 1);
    vram_draw_box(vram, 0, 9, 128, 55, 1);

    char line[32];
    int kills = _g->totalkills > 0 ? (_g->player.killcount * 100) / _g->totalkills : 100;
    int items = _g->totalitems > 0 ? (_g->player.itemcount * 100) / _g->totalitems : 100;
    int sec   = _g->totalsecret > 0 ? (_g->player.secretcount * 100) / _g->totalsecret : 100;
    snprintf(line, sizeof(line), "KILLS:   %3d%%", kills);
    draw_mini_text(vram, 22, 16, line, 0);
    snprintf(line, sizeof(line), "ITEMS:   %3d%%", items);
    draw_mini_text(vram, 22, 25, line, 0);
    snprintf(line, sizeof(line), "SECRETS: %3d%%", sec);
    draw_mini_text(vram, 22, 34, line, 0);

    vram_fill_rect(vram, 18, 46, 92, 9, 1);
    draw_centered_text(vram, 48, "PRESS EXE TO CONT", 1);
}

/* ---- Crisp Mini-HUD & Toast Overlay ---- */

static void draw_mini_hud(uint8_t *vram)
{
    /* 1px clean light separator at y=56, solid dark bar y=57..63 */
    memset(vram + 56 * 16, 0x00, 16);
    memset(vram + 57 * 16, 0xFF, 7 * 16);

    if (!_g) return;
    const player_t *p = &_g->player;
    int hp = p->health;
    if (hp < 0) hp = 0;
    if (hp > 999) hp = 999;
    int arm = p->armorpoints;
    if (arm < 0) arm = 0;
    if (arm > 999) arm = 999;

    int ammo = 0;
    ammotype_t at = weaponinfo[p->readyweapon].ammo;
    if (at < NUMAMMO) ammo = p->ammo[at];
    else ammo = -1;

    char buf[36];
    if (ammo >= 0) {
        snprintf(buf, sizeof(buf), "HP:%3d AR:%3d AM:%3d", hp, arm, ammo);
    } else {
        snprintf(buf, sizeof(buf), "HP:%3d AR:%3d AM:---", hp, arm);
    }
    draw_mini_text(vram, 2, 58, buf, 1);

    /* Key indicators on far right (B/Y/R) */
    char keys[4];
    int kp = 0;
    if (p->cards[it_bluecard] || p->cards[it_blueskull]) keys[kp++] = 'B';
    if (p->cards[it_yellowcard] || p->cards[it_yellowskull]) keys[kp++] = 'Y';
    if (p->cards[it_redcard] || p->cards[it_redskull]) keys[kp++] = 'R';
    keys[kp] = '\0';
    if (kp > 0) {
        draw_mini_text(vram, 114, 58, keys, 1);
    }
}

static void draw_top_banner(uint8_t *vram, const char *msg)
{
    vram_fill_rect(vram, 0, 0, 128, 7, 1);
    draw_mini_text(vram, 2, 1, msg, 1);
}

/* ---- 3D Gameplay & Automap Monochrome Blitters ---- */

static void render_automap_crisp(uint8_t *vram, const byte *srcBuffer, int dst_h, int src_h, int stride)
{
    const uint8_t *ylut = (dst_h == 56) ? s_ylut_hud : s_ylut_full;
    memset(vram, 0, (size_t)dst_h * 16u);
    for (int dy = 0; dy < dst_h; dy++) {
        int sy0 = ylut[dy];
        int sy1 = sy0 + 1;
        if (sy1 >= src_h) sy1 = src_h - 1;
        const byte *row0 = srcBuffer + sy0 * stride;
        const byte *row1 = srcBuffer + sy1 * stride;
        uint8_t *dst_row = vram + (dy << 4);
        for (int bx = 0; bx < 16; bx++) {
            uint8_t out_byte = 0;
            int base_x = bx << 3;
            for (int bit = 0; bit < 8; bit++) {
                uint8_t sx = s_xlut[base_x + bit];
                /* Automap draws bright colored lines over black (luma==0): make any line dark ink */
                if (s_luma[row0[sx]] > 24 || s_luma[row0[sx + 1]] > 24 ||
                    s_luma[row1[sx]] > 24 || s_luma[row1[sx + 1]] > 24) {
                    out_byte |= (uint8_t)(0x80u >> bit);
                }
            }
            dst_row[bx] = out_byte;
        }
    }
}

static void downsample_2x2(const byte *srcBuffer, int dst_h, int src_h, int stride)
{
    const uint8_t *ylut = (dst_h == 56) ? s_ylut_hud : s_ylut_full;
    for (int dy = 0; dy < dst_h; dy++) {
        int sy0 = ylut[dy];
        int sy1 = sy0 + 1;
        if (sy1 >= src_h) sy1 = src_h - 1;
        const byte *row0 = srcBuffer + sy0 * stride;
        const byte *row1 = srcBuffer + sy1 * stride;
        uint8_t *dst = s_luma_buf[dy];

        for (int dx = 0; dx < 128; dx++) {
            uint8_t sx = s_xlut[dx];
            uint32_t sum = (uint32_t)s_luma[row0[sx]]
                         + (uint32_t)s_luma[row0[sx + 1]]
                         + (uint32_t)s_luma[row1[sx]]
                         + (uint32_t)s_luma[row1[sx + 1]];
            dst[dx] = (uint8_t)(sum >> 2);
        }
    }
}

/* Fast edge-preserving 4-neighbor denoise: removes brick/gravel salt-and-pepper static
 * while keeping wall corners, doorways, enemies, and weapon silhouettes razor sharp. */
static void smooth_edge_preserving(int dst_h)
{
    for (int y = 0; y < dst_h; y++) {
        const uint8_t *row = s_luma_buf[y];
        const uint8_t *row_u = s_luma_buf[y > 0 ? y - 1 : 0];
        const uint8_t *row_d = s_luma_buf[y + 1 < dst_h ? y + 1 : dst_h - 1];
        uint8_t *out = s_smooth_buf[y];

        for (int x = 0; x < 128; x++) {
            int c = (int)row[x];
            int sum = c << 1;
            int w = 2;

            int v;
            if (x > 0) {
                v = (int)row[x - 1];
                int d = v - c;
                if (d > -52 && d < 52) { sum += v; w++; }
            }
            if (x < 127) {
                v = (int)row[x + 1];
                int d = v - c;
                if (d > -52 && d < 52) { sum += v; w++; }
            }
            v = (int)row_u[x];
            if (v - c > -52 && v - c < 52) { sum += v; w++; }
            v = (int)row_d[x];
            if (v - c > -52 && v - c < 52) { sum += v; w++; }

            /* Fast exact divide for w in {2,3,4,5,6} */
            if (w == 6) out[x] = (uint8_t)((sum * 171) >> 10);
            else if (w == 5) out[x] = (uint8_t)((sum * 205) >> 10);
            else if (w == 4) out[x] = (uint8_t)(sum >> 2);
            else if (w == 3) out[x] = (uint8_t)((sum * 341) >> 10);
            else out[x] = (uint8_t)(sum >> 1);
        }
    }
}

static void blit_crisp_bayer2(uint8_t *vram, int dst_h)
{
    for (int y = 0; y < dst_h; y++) {
        const uint8_t *src = s_smooth_buf[y];
        const uint8_t *bayer = s_bayer2[y & 1];
        uint8_t *dst_row = vram + (y << 4);
        uint8_t t0 = bayer[0];
        uint8_t t1 = bayer[1];

        for (int bx = 0; bx < 16; bx++) {
            uint8_t out_byte = 0;
            int base_x = bx << 3;
            if (src[base_x + 0] < t0) out_byte |= 0x80u;
            if (src[base_x + 1] < t1) out_byte |= 0x40u;
            if (src[base_x + 2] < t0) out_byte |= 0x20u;
            if (src[base_x + 3] < t1) out_byte |= 0x10u;
            if (src[base_x + 4] < t0) out_byte |= 0x08u;
            if (src[base_x + 5] < t1) out_byte |= 0x04u;
            if (src[base_x + 6] < t0) out_byte |= 0x02u;
            if (src[base_x + 7] < t1) out_byte |= 0x01u;
            dst_row[bx] = out_byte;
        }
    }
}

static void blit_atkinson(uint8_t *vram, int dst_h)
{
    int16_t err_rows[3][132];
    memset(err_rows, 0, sizeof(err_rows));

    for (int y = 0; y < dst_h; y++) {
        int r0 = y % 3;
        int r1 = (y + 1) % 3;
        int r2 = (y + 2) % 3;
        if (y + 2 < dst_h) {
            memset(err_rows[r2], 0, sizeof(err_rows[r2]));
        }

        const uint8_t *src = s_smooth_buf[y];
        uint8_t *dst_row = vram + (y << 4);

        for (int bx = 0; bx < 16; bx++) {
            uint8_t out_byte = 0;
            int base_x = bx << 3;
            for (int bit = 0; bit < 8; bit++) {
                int x = base_x + bit;
                int val = (int)src[x] + err_rows[r0][x + 1];

                int new_v;
                if (val >= 128) {
                    new_v = 255;
                } else {
                    new_v = 0;
                    out_byte |= (uint8_t)(0x80u >> bit);
                }

                int e = (val - new_v) >> 3;
                err_rows[r0][x + 2] += (int16_t)e;
                err_rows[r0][x + 3] += (int16_t)e;
                err_rows[r1][x]     += (int16_t)e;
                err_rows[r1][x + 1] += (int16_t)e;
                err_rows[r1][x + 2] += (int16_t)e;
                err_rows[r2][x + 1] += (int16_t)e;
            }
            dst_row[bx] = out_byte;
        }
    }
}

static void draw_crosshair(uint8_t *vram, int dst_h)
{
    int cx = 64;
    int cy = dst_h >> 1;
    /* Crisp open-center 5x5 crosshair with light halo around tips */
    vram_set_pixel(vram, cx, cy, 0);
    vram_set_pixel(vram, cx - 1, cy, 0);
    vram_set_pixel(vram, cx + 1, cy, 0);
    vram_set_pixel(vram, cx, cy - 1, 0);
    vram_set_pixel(vram, cx, cy + 1, 0);

    vram_set_pixel(vram, cx - 2, cy, 1);
    vram_set_pixel(vram, cx - 3, cy, 1);
    vram_set_pixel(vram, cx + 2, cy, 1);
    vram_set_pixel(vram, cx + 3, cy, 1);
    vram_set_pixel(vram, cx, cy - 2, 1);
    vram_set_pixel(vram, cx, cy - 3, 1);
    vram_set_pixel(vram, cx, cy + 2, 1);
    vram_set_pixel(vram, cx, cy + 3, 1);
}

/* Architectural 1-bit Clear-3D renderer:
 * - Clean white ceiling & light sparse-dotted floor (zero texture clutter)
 * - Orientation + distance shaded walls with razor-sharp 1px black architectural outlines
 * - Distinct horizontal-ribbed doors & switches
 * - 1px white halo + solid black silhouette outline around every enemy, barrel, pickup & weapon
 * - Crisp center crosshair */
static void blit_clear_3d(uint8_t *vram, const byte *srcBuffer, int dst_h, int src_h, int stride)
{
    const uint8_t *ylut = (dst_h == 56) ? s_ylut_hud : s_ylut_full;

    /* 1. Downsample 120x128 semantic tags -> 128x56 (stored in s_smooth_buf)
     *    and sample sprite/weapon luminance into s_luma_buf. */
    for (int dy = 0; dy < dst_h; dy++) {
        int sy0 = ylut[dy];
        int sy1 = (dy + 1 < dst_h) ? (int)ylut[dy + 1] - 1 : src_h - 1;
        if (sy1 < sy0) sy1 = sy0;
        if (sy1 > 127) sy1 = 127;

        uint8_t *trow = s_smooth_buf[dy];
        uint8_t *lrow = s_luma_buf[dy];

        for (int dx = 0; dx < 128; dx++) {
            int sx = (dx * 120) >> 7;
            uint8_t best = FX_TAG_CEIL;
            uint8_t best_luma = 128;

            for (int sy = sy0; sy <= sy1; sy++) {
                uint8_t t = s_fx_tag[sy][sx];
                if (t >= best) {
                    best = t;
                    if (t >= FX_TAG_SPRITE) {
                        best_luma = s_luma[srcBuffer[sy * stride + (sx << 1)]];
                    }
                }
            }
            trow[dx] = best;
            lrow[dx] = best_luma;
        }
    }

    /* 2. Render background layer (ceil, floor, walls, doors, architectural edges) */
    for (int y = 0; y < dst_h; y++) {
        const uint8_t *trow = s_smooth_buf[y];
        uint8_t *dst_row = vram + (y << 4);

        for (int bx = 0; bx < 16; bx++) {
            uint8_t out_byte = 0;
            int base_x = bx << 3;
            for (int bit = 0; bit < 8; bit++) {
                int x = base_x + bit;
                uint8_t t = trow[x];
                int dark = 0;

                if (t == FX_TAG_EDGE) {
                    dark = 1;
                } else if (t == FX_TAG_DOOR) {
                    /* Horizontal-ribbed door/switch pattern */
                    dark = ((y & 1) == 0 && (x & 3) != 0);
                } else if ((t & 0xF8u) == FX_TAG_WALL) {
                    uint8_t shade = t & 3u;
                    if (shade == 0) {
                        dark = 0;
                    } else if (shade == 1) {
                        dark = (((x + y) & 3) == 0 && (y & 1) == 0);
                    } else if (shade == 2) {
                        dark = (((x + y) & 3) == 0);
                    } else {
                        dark = (((x ^ y) & 1) == 0);
                    }
                } else if (t == FX_TAG_FLOOR) {
                    /* Ultra-clean sparse floor dots for spatial grounding without noise */
                    dark = (((x + (y << 1)) & 7) == 0 && (y & 1) == 0);
                }

                if (dark) {
                    out_byte |= (uint8_t)(0x80u >> bit);
                }
            }
            dst_row[bx] = out_byte;
        }
    }

    /* 3. Pass for World Sprites (enemies, barrels, pickups, fireballs):
     *    1px bright white halo + solid 1px black outline + crisp dark-biased interior. */
    for (int y = 0; y < dst_h; y++) {
        const uint8_t *trow = s_smooth_buf[y];
        for (int x = 0; x < 128; x++) {
            if (trow[x] != FX_TAG_SPRITE) continue;
            if (x > 0 && trow[x - 1] < FX_TAG_SPRITE) vram_set_pixel(vram, x - 1, y, 0);
            if (x < 127 && trow[x + 1] < FX_TAG_SPRITE) vram_set_pixel(vram, x + 1, y, 0);
            if (y > 0 && s_smooth_buf[y - 1][x] < FX_TAG_SPRITE) vram_set_pixel(vram, x, y - 1, 0);
            if (y + 1 < dst_h && s_smooth_buf[y + 1][x] < FX_TAG_SPRITE) vram_set_pixel(vram, x, y + 1, 0);
        }
    }
    for (int y = 0; y < dst_h; y++) {
        const uint8_t *trow = s_smooth_buf[y];
        const uint8_t *lrow = s_luma_buf[y];
        const uint8_t *bayer = s_bayer2[y & 1];
        for (int x = 0; x < 128; x++) {
            if (trow[x] != FX_TAG_SPRITE) continue;
            int border = (x == 0 || trow[x - 1] != FX_TAG_SPRITE ||
                          x == 127 || trow[x + 1] != FX_TAG_SPRITE ||
                          y == 0 || s_smooth_buf[y - 1][x] != FX_TAG_SPRITE ||
                          y + 1 == dst_h || s_smooth_buf[y + 1][x] != FX_TAG_SPRITE);
            int dark = border ? 1 : (lrow[x] < (uint8_t)(bayer[x & 1] > 180 ? 255 : bayer[x & 1] + 75));
            vram_set_pixel(vram, x, y, dark);
        }
    }

    /* 4. Pass for Player Weapon: 1px white halo + solid black outline + clean gun shading. */
    for (int y = 0; y < dst_h; y++) {
        const uint8_t *trow = s_smooth_buf[y];
        for (int x = 0; x < 128; x++) {
            if (trow[x] != FX_TAG_WEAPON) continue;
            if (x > 0 && trow[x - 1] != FX_TAG_WEAPON) vram_set_pixel(vram, x - 1, y, 0);
            if (x < 127 && trow[x + 1] != FX_TAG_WEAPON) vram_set_pixel(vram, x + 1, y, 0);
            if (y > 0 && s_smooth_buf[y - 1][x] != FX_TAG_WEAPON) vram_set_pixel(vram, x, y - 1, 0);
            if (y + 1 < dst_h && s_smooth_buf[y + 1][x] != FX_TAG_WEAPON) vram_set_pixel(vram, x, y + 1, 0);
        }
    }
    for (int y = 0; y < dst_h; y++) {
        const uint8_t *trow = s_smooth_buf[y];
        const uint8_t *lrow = s_luma_buf[y];
        const uint8_t *bayer = s_bayer2[y & 1];
        for (int x = 0; x < 128; x++) {
            if (trow[x] != FX_TAG_WEAPON) continue;
            int border = (x == 0 || trow[x - 1] != FX_TAG_WEAPON ||
                          x == 127 || trow[x + 1] != FX_TAG_WEAPON ||
                          y == 0 || s_smooth_buf[y - 1][x] != FX_TAG_WEAPON ||
                          y + 1 == dst_h || s_smooth_buf[y + 1][x] != FX_TAG_WEAPON);
            int dark = border ? 1 : (lrow[x] < bayer[x & 1]);
            vram_set_pixel(vram, x, y, dark);
        }
    }

    /* 5. Crisp open-center crosshair */
    draw_crosshair(vram, dst_h);
}

static void blit_gray4(uint8_t *vram, int dst_h)
{
    const uint8_t gray_t = s_gray_thresh[s_frame_phase & 3u];
    s_frame_phase++;

    for (int y = 0; y < dst_h; y++) {
        const uint8_t *src = s_luma_buf[y];
        uint8_t *dst_row = vram + (y << 4);
        for (int bx = 0; bx < 16; bx++) {
            uint8_t out_byte = 0;
            int base_x = bx << 3;
            for (int bit = 0; bit < 8; bit++) {
                if (src[base_x + bit] < gray_t) {
                    out_byte |= (uint8_t)(0x80u >> bit);
                }
            }
            dst_row[bx] = out_byte;
        }
    }
}

void I_FinishUpdate_e32(const byte *srcBuffer, const byte *pallete,
                        const unsigned int width, const unsigned int height)
{
    (void)pallete;
    (void)width;
    (void)height;
    if (!s_vram || !srcBuffer) return;

    /* 1. Crisp native 128x64 menus, title screen, and intermission */
    if (_g) {
        if (_g->menuactive) {
            draw_native_menu(s_vram);
            casio_put_disp_dd();
            return;
        }
        if (_g->gamestate == GS_DEMOSCREEN) {
            draw_native_title(s_vram);
            casio_put_disp_dd();
            return;
        }
        if (_g->gamestate == GS_INTERMISSION) {
            draw_native_intermission(s_vram);
            casio_put_disp_dd();
            return;
        }
    }

    /* 2. 3D Gameplay & Automap */
    const int use_hud = (s_mini_hud && _g && _g->gamestate == GS_LEVEL);
    const int dst_h = use_hud ? 56 : 64;
    const int src_h = use_hud ? (SCREENHEIGHT - ST_SCALED_HEIGHT) : SCREENHEIGHT;
    const int stride = SCREENWIDTH * 2; /* 240 bytes per row */

    if (_g && (_g->automapmode & am_active) && !(_g->automapmode & am_overlay)) {
        render_automap_crisp(s_vram, srcBuffer, dst_h, src_h, stride);
    } else if (s_render_mode == 0) {
        blit_clear_3d(s_vram, srcBuffer, dst_h, src_h, stride);
    } else {
        downsample_2x2(srcBuffer, dst_h, src_h, stride);
        if (s_render_mode == 1) {
            smooth_edge_preserving(dst_h);
            blit_crisp_bayer2(s_vram, dst_h);
            draw_crosshair(s_vram, dst_h);
        } else {
            blit_gray4(s_vram, dst_h);
            draw_crosshair(s_vram, dst_h);
        }
    }

    if (use_hud) {
        draw_mini_hud(s_vram);
    }

    /* Brief crisp top toast (render mode toggle) or Doom pickup message */
    if (s_toast_until_ms != 0 && fx_get_ms() < s_toast_until_ms) {
        draw_top_banner(s_vram, s_toast_text);
    } else if (_g && _g->gamestate == GS_LEVEL && _g->message_on && _g->player.message) {
        draw_top_banner(s_vram, _g->player.message);
    }

    casio_put_disp_dd();
}

/* Direct SH7305 KEYSC matrix polling: word = row >> 1, bit = col + ((row & 1) << 3) */
static inline int keysc_down(int row, int col)
{
    uint16_t w = KEYSC_DATA[row >> 1];
    return (w >> (col + ((row & 1) << 3))) & 1;
}

/* Bit flags for our calculator Doom controls */
enum {
    BTN_UP      = 1u << 0,
    BTN_DOWN    = 1u << 1,
    BTN_LEFT    = 1u << 2,
    BTN_RIGHT   = 1u << 3,
    BTN_FIRE    = 1u << 4,  /* SHIFT / ALPHA */
    BTN_USE     = 1u << 5,  /* EXE / OPTN */
    BTN_STRAFEL = 1u << 6,  /* F1 / ( */
    BTN_STRAFER = 1u << 7,  /* F2 / ) */
    BTN_WEAP    = 1u << 8,  /* F3 */
    BTN_MAP     = 1u << 9,  /* F4 */
    BTN_MENU    = 1u << 10, /* EXIT -> Doom menu */
    BTN_MODE    = 1u << 11, /* F5 -> cycle ATKINSON / SHARP / GRAY4 */
    BTN_HUD     = 1u << 12, /* F6 -> toggle Mini-HUD */
    BTN_QUIT    = 1u << 13, /* MENU -> return to Casio OS */
};

static uint16_t poll_calc_buttons(void)
{
    uint16_t m = 0;
    if (keysc_down(8, 1)) m |= BTN_UP;      /* ▲ */
    if (keysc_down(7, 2)) m |= BTN_DOWN;    /* ▼ */
    if (keysc_down(8, 2)) m |= BTN_LEFT;    /* ◀ */
    if (keysc_down(7, 1)) m |= BTN_RIGHT;   /* ▶ */
    if (keysc_down(8, 6) || keysc_down(7, 6)) m |= BTN_FIRE;    /* SHIFT / ALPHA */
    if (keysc_down(1, 2) || keysc_down(8, 5)) m |= BTN_USE;     /* EXE / OPTN */
    if (keysc_down(9, 6) || keysc_down(5, 4)) m |= BTN_STRAFEL; /* F1 / ( */
    if (keysc_down(9, 5) || keysc_down(5, 3)) m |= BTN_STRAFER; /* F2 / ) */
    if (keysc_down(9, 4)) m |= BTN_WEAP;    /* F3 */
    if (keysc_down(9, 3)) m |= BTN_MAP;     /* F4 */
    if (keysc_down(7, 3)) m |= BTN_MENU;    /* EXIT */
    if (keysc_down(9, 2)) m |= BTN_MODE;    /* F5 */
    if (keysc_down(9, 1)) m |= BTN_HUD;     /* F6 */
    if (keysc_down(8, 3)) m |= BTN_QUIT;    /* MENU */
    return m;
}

static void post_key(int key, int down)
{
    event_t ev;
    ev.type = down ? ev_keydown : ev_keyup;
    ev.data1 = key;
    ev.data2 = 0;
    ev.data3 = 0;
    D_PostEvent(&ev);
}

void I_ProcessKeyEvents(void)
{
    uint16_t held = poll_calc_buttons();
    uint16_t down = (uint16_t)(held & ~s_prev_buttons);
    uint16_t up   = (uint16_t)(s_prev_buttons & ~held);
    s_prev_buttons = held;

    if (down & BTN_QUIT) {
        g_doom_quit = 1;
        return;
    }
    if (down & BTN_MODE) {
        s_render_mode = (uint8_t)((s_render_mode + 1u) % 3u);
        g_fx_clear_mode = (s_render_mode == 0) ? 1u : 0u;
        if (s_render_mode == 0) show_toast("MODE: CLEAR 3D");
        else if (s_render_mode == 1) show_toast("MODE: TEXTURED");
        else show_toast("MODE: GRAYSCALE");
    }
    if (down & BTN_HUD) {
        s_mini_hud ^= 1u;
    }

    static const struct { uint16_t mask; int key; } map[] = {
        { BTN_UP,      KEYD_UP     },
        { BTN_DOWN,    KEYD_DOWN   },
        { BTN_LEFT,    KEYD_LEFT   },
        { BTN_RIGHT,   KEYD_RIGHT  },
        { BTN_USE,     KEYD_A      },
        { BTN_FIRE,    KEYD_B      },
        { BTN_STRAFEL, KEYD_L      },
        { BTN_STRAFER, KEYD_R      },
        { BTN_MENU,    KEYD_START  },
        { BTN_MAP,     KEYD_SELECT },
    };

    for (unsigned i = 0; i < sizeof(map) / sizeof(map[0]); i++) {
        if (down & map[i].mask) post_key(map[i].key, 1);
        if (up   & map[i].mask) post_key(map[i].key, 0);
    }

    /* F3 cycles weapon by synthesizing GBADoom's A+R chord */
    if (down & BTN_WEAP) {
        post_key(KEYD_A, 1);
        post_key(KEYD_R, 1);
    }
    if (up & BTN_WEAP) {
        post_key(KEYD_R, 0);
        post_key(KEYD_A, 0);
    }
}

void I_Error(const char *error, ...)
{
    char msg[128];
    va_list v;
    va_start(v, error);
    vsnprintf(msg, sizeof(msg), error, v);
    va_end(v);

    if (s_vram) {
        memset(s_vram, 0, 1024);
        draw_mini_text(s_vram, 2, 4, "DOOM ERROR:", 0);
        int y = 14;
        const char *p = msg;
        while (*p && y < 56) {
            char line[32];
            int n = 0;
            while (*p && *p != '\n' && n < 30) line[n++] = *p++;
            if (*p == '\n') p++;
            line[n] = '\0';
            draw_mini_text(s_vram, 2, y, line, 0);
            y += 7;
        }
        draw_mini_text(s_vram, 2, 56, "PRESS MENU OR EXIT", 0);
        casio_put_disp_dd();
    }

    while (poll_calc_buttons() & (BTN_QUIT | BTN_MENU)) {}
    while (!(poll_calc_buttons() & (BTN_QUIT | BTN_MENU))) {}
    g_doom_quit = 1;
}

void I_Quit_e32(void)
{
    g_doom_quit = 1;
}
