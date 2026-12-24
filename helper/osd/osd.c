/* OSD output for the XREAL One Pro launcher.
 *
 * The layer setup is taken from the proven player build (xreal-one-pro-player):
 * 1920x1080 frame in the OSD video layer, RGB565 with the VO scaler path so the
 * layer runs at the panel rate, MMZ-cached buffers, two eyes fed from the same
 * frame. No video, no YUV path - the launcher only draws UI. */

#include "osd.h"

#include <dlfcn.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "font8x16.h"

_Static_assert(offsetof(struct display_frame, plane_stride) == 0x5c, "display stride ABI");
_Static_assert(offsetof(struct display_frame, phys_addr) == 0xf0, "display phys ABI");
_Static_assert(offsetof(struct display_frame, pixels) == 0x120, "display buffer ABI");
_Static_assert(sizeof(struct display_frame) == 0x2a8, "display frame ABI");
_Static_assert(sizeof(struct display_pool_config) == 40, "display pool ABI");

static const int layer_ids[] = {1, 17};

static inline uint32_t *pixels_of(struct osd *d) {
    return d->cached_pixels[d->current] ? d->cached_pixels[d->current] : d->frames[d->current].pixels;
}

int osd_open(struct osd *d, int rgb565) {
    memset(d, 0, sizeof(*d));
    void *lib = dlopen("/lib/libdisplayservice.so", RTLD_NOW | RTLD_GLOBAL);
    if (!lib) {
        printf("osd: cannot load libdisplayservice: %s\n", dlerror());
        return -1;
    }

    int (*init)(void) = dlsym(lib, "AR_MPI_SYS_Init");
    int (*create_pool)(struct display_pool_config *) = dlsym(lib, "AR_MPI_VB_CreatePool");
    int (*allocate)(struct display_frame *) = dlsym(lib, "get_osd_vb_frame");
    int (*enable)(int, int, int, int, int, int) = dlsym(lib, "enable_osd_vo_layer");
    int (*set_layer_attr)(int, const void *) = dlsym(lib, "AR_MPI_VO_SetVideoLayerAttr");
    int (*set_layer_pos)(int, const void *) = dlsym(lib, "AR_MPI_VO_SetVideoLayerPos");
    int (*set_buf_len)(int, uint32_t) = dlsym(lib, "AR_MPI_VO_SetDisplayBufLen");
    int (*enable_layer)(int) = dlsym(lib, "AR_MPI_VO_EnableVideoLayer");
    int (*set_chn_attr)(int, int, const void *) = dlsym(lib, "AR_MPI_VO_SetChnAttr");
    int (*enable_chn)(int, int) = dlsym(lib, "AR_MPI_VO_EnableChn");
    d->destroy_pool = dlsym(lib, "AR_MPI_VB_DestroyPool");
    d->free_frame = dlsym(lib, "put_osd_vb_frame");
    d->disable_channel = dlsym(lib, "AR_MPI_VO_DisableChn");
    d->disable_layer = dlsym(lib, "AR_MPI_VO_DisableVideoLayer");
    d->send = dlsym(lib, "send_frame_to_osd");
    if (!init || !create_pool || !allocate || !enable || !d->destroy_pool || !d->free_frame ||
        !d->disable_channel || !d->disable_layer || !d->send || init() != 0) {
        puts("osd: display API unavailable");
        return -1;
    }

    int can_vo_scale = (set_layer_attr && set_layer_pos && enable_layer && set_chn_attr && enable_chn);
    d->width = OSD_WIDTH;
    d->height = OSD_HEIGHT;
    d->rgb565 = (rgb565 && can_vo_scale) ? 1 : 0;
    uint32_t format = d->rgb565 ? OSD_FORMAT_RGB565 : OSD_FORMAT_ARGB;
    uint32_t bpp = d->rgb565 ? 2u : 4u;
    d->frame_bytes = (uint32_t)d->width * (uint32_t)d->height * bpp;
    d->num_buffers = d->rgb565 ? OSD_MAX_BUFFERS : 2;

    struct display_pool_config cfg = {.block_size = d->frame_bytes, .block_count = (uint32_t)d->num_buffers};
    d->pool = create_pool(&cfg);
    while (d->pool < 0 && d->num_buffers > 2) {
        d->num_buffers--;
        cfg.block_count = (uint32_t)d->num_buffers;
        d->pool = create_pool(&cfg);
    }
    if (d->pool < 0) {
        puts("osd: cannot create the buffer pool");
        return -1;
    }

    void *hal = dlopen("/usr/lib/libhal_sys.so", RTLD_LAZY | RTLD_GLOBAL);
    if (hal) {
        d->mmap_cache = dlsym(hal, "ar_hal_sys_mmap_cache");
        d->munmap_cache = dlsym(hal, "ar_hal_sys_munmap");
        d->flush_cache = dlsym(hal, "ar_hal_sys_mmz_flush_cache");
        d->flush_cache_pa = dlsym(hal, "ar_hal_sys_mmz_flush_cache_pa");
    }

    int cached_ok = 0;
    for (int i = 0; i < d->num_buffers; i++) {
        struct display_frame *frame = &d->frames[i];
        *frame = (struct display_frame){
            .width = (uint32_t)d->width, .height = (uint32_t)d->height, .format = format,
            .stride = (uint32_t)d->width, .size = d->frame_bytes, .pool = (uint32_t)d->pool,
        };
        if (allocate(frame) != 0) {
            puts("osd: cannot allocate a frame");
            return -1;
        }
        d->allocated++;
        if (d->rgb565) frame->plane_stride = (((uint32_t)d->width * 2u) + 127u) & ~127u;
        if (!frame->pixels || frame->pixels == (void *)-1) {
            puts("osd: cannot map the frame");
            return -1;
        }
        if (d->mmap_cache && d->munmap_cache && (d->flush_cache || d->flush_cache_pa) &&
            frame->phys_addr >= 0x33000000ULL && frame->phys_addr < 0x40000000ULL) {
            void *cached = d->mmap_cache(frame->phys_addr, d->frame_bytes);
            if (cached && cached != (void *)-1) {
                d->cached_pixels[i] = (uint32_t *)cached;
                cached_ok++;
            }
        }
    }

    for (int eye = 0; eye < 2; eye++) {
        d->enabled++;
        int ok = 0;
        if (can_vo_scale) {
            uint8_t attr[0x68] = {0};
            uint32_t w = OSD_WIDTH, h = OSD_HEIGHT;
            float fps = 120.0f;
            uint32_t stride = ((w * bpp) + 127u) & ~127u;
            uint32_t one = 1;
            int32_t pos[2] = {0, 0};
            uint32_t chn[5] = {0, 0, 0, w, h};
            int layer = layer_ids[eye];
            memcpy(attr + 0x08, &w, 4);
            memcpy(attr + 0x0c, &h, 4);
            memcpy(attr + 0x10, &w, 4);
            memcpy(attr + 0x14, &h, 4);
            memcpy(attr + 0x18, &fps, 4);
            memcpy(attr + 0x1c, &format, 4);
            memcpy(attr + 0x34, &stride, 4);
            memcpy(attr + 0x64, &one, 4);
            d->disable_channel(layer, 0);
            d->disable_layer(layer);
            if (set_buf_len && d->num_buffers >= 3) set_buf_len(layer, 2);
            int r_attr = set_layer_attr(layer, attr);
            int r_pos = r_attr == 0 ? set_layer_pos(layer, pos) : -1;
            int r_en = r_pos == 0 ? enable_layer(layer) : -1;
            int r_chn = r_en == 0 ? set_chn_attr(layer, 0, chn) : -1;
            int r_ech = r_chn == 0 ? enable_chn(layer, 0) : -1;
            if (r_ech == 0) {
                ok = 1;
            } else {
                printf("osd: VO setup eye %d failed: attr=%d pos=%d en=%d chn=%d ech=%d\n",
                       eye, r_attr, r_pos, r_en, r_chn, r_ech);
            }
        }
        if (!ok && enable(eye, 0, 0, d->width, d->height, OSD_FORMAT_ARGB) != 0) {
            printf("osd: cannot enable layer %d\n", eye);
            return -1;
        }
    }

    printf("osd: ready %dx%d %s, buffers=%d cached=%d/%d\n", d->width, d->height,
           d->rgb565 ? "RGB565" : "ARGB8888", d->num_buffers, cached_ok, d->num_buffers);
    fflush(stdout);
    return 0;
}

void osd_init_headless(struct osd *d, void *buf, int width, int height, int rgb565) {
    memset(d, 0, sizeof(*d));
    d->headless = 1;
    d->width = width;
    d->height = height;
    d->rgb565 = rgb565 ? 1 : 0;
    d->num_buffers = 1;
    d->current = 0;
    d->pool = -1;
    d->cached_pixels[0] = (uint32_t *)buf;
    d->frame_bytes = (uint32_t)width * (uint32_t)height * (rgb565 ? 2u : 4u);
}

int osd_present(struct osd *d) {
    return osd_present_rows(d, 0, d->height);
}

int osd_present_rows(struct osd *d, int top, int bottom) {
    if (d->headless) return 0;
    struct display_frame *frame = &d->frames[d->current];
    if (d->cached_pixels[d->current]) {
        int rc = -1;
        /* A row is a whole number of cache lines (3840 or 7680 bytes). */
        uint32_t row = (uint32_t)d->width * (d->rgb565 ? 2u : 4u);
        uint32_t offset = (uint32_t)top * row, bytes = (uint32_t)(bottom - top) * row;
        uint8_t *pixels = (uint8_t *)d->cached_pixels[d->current] + offset;
        if (bytes == 0) rc = 0;
        else if (d->flush_cache) rc = d->flush_cache(frame->phys_addr + offset, pixels, bytes);
        if (rc != 0 && d->flush_cache_pa) rc = d->flush_cache_pa(frame->phys_addr + offset, bytes);
    }
    int left = d->send(0, frame);
    int right = d->send(1, frame);
    if (left || right) {
        printf("osd: submit failed left=%d right=%d\n", left, right);
        return -1;
    }
    /* Advance like the player does: the VO only picks up a frame when a
     * different buffer arrives, so re-sending the same one leaves the screen
     * frozen on the first image while the drawing code happily updates it. */
    d->current = (d->current + 1) % d->num_buffers;
    return 0;
}

void osd_close(struct osd *d) {
    for (int i = 0; i < d->enabled; i++) {
        if (d->disable_channel) d->disable_channel(layer_ids[i], 0);
        if (d->disable_layer) d->disable_layer(layer_ids[i]);
    }
    for (int i = 0; i < OSD_MAX_BUFFERS; i++) {
        if (d->cached_pixels[i] && d->munmap_cache) {
            d->munmap_cache(d->cached_pixels[i], d->frame_bytes);
            d->cached_pixels[i] = NULL;
        }
    }
    for (int i = 0; i < d->allocated; i++) d->free_frame(&d->frames[i]);
    if (d->pool >= 0 && d->destroy_pool) d->destroy_pool(d->pool);
    d->pool = -1;
    d->allocated = 0;
    d->enabled = 0;
}

static inline void fill_row_565(uint16_t *line, int width, uint16_t color) {
    int col = 0;
    if (width >= 4) {
        uint64_t c4 = (uint64_t)color;
        c4 |= c4 << 16;
        c4 |= c4 << 32;
        while (col < width && (((uintptr_t)(line + col)) & 7u)) {
            line[col++] = color;
        }
        uint64_t *q = (uint64_t *)(line + col);
        int nq = (width - col) / 4;
        for (int i = 0; i < nq; i++) q[i] = c4;
        col += nq * 4;
    }
    while (col < width) line[col++] = color;
}

void osd_fill(struct osd *d, int x, int y, int width, int height, uint8_t shade) {
    if (x < 0) { width += x; x = 0; }
    if (y < 0) { height += y; y = 0; }
    if (x + width > d->width) width = d->width - x;
    if (y + height > d->height) height = d->height - y;
    if (width <= 0 || height <= 0) return;
    if (d->rgb565) {
        uint16_t color = (uint16_t)(((shade >> 3) << 11) | ((shade >> 2) << 5) | (shade >> 3));
        uint16_t *px = (uint16_t *)pixels_of(d);
        for (int row = y; row < y + height; row++) {
            fill_row_565(px + row * d->width + x, width, color);
        }
        return;
    }
    uint32_t color = 0xff000000u | (uint32_t)shade * 0x010101u;
    uint32_t *px = pixels_of(d);
    for (int row = y; row < y + height; row++) {
        uint32_t *line = px + row * d->width + x;
        for (int col = 0; col < width; col++) line[col] = color;
    }
}

void osd_box(struct osd *d, int x, int y, int width, int height, int r, int g, int b) {
    if (x < 0) { width += x; x = 0; }
    if (y < 0) { height += y; y = 0; }
    if (x + width > d->width) width = d->width - x;
    if (y + height > d->height) height = d->height - y;
    if (width <= 0 || height <= 0) return;
    if (r < 0) r = 0; if (r > 255) r = 255;
    if (g < 0) g = 0; if (g > 255) g = 255;
    if (b < 0) b = 0; if (b > 255) b = 255;
    if (d->rgb565) {
        uint16_t color = (uint16_t)(((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3));
        uint16_t *px = (uint16_t *)pixels_of(d);
        for (int row = y; row < y + height; row++) {
            fill_row_565(px + row * d->width + x, width, color);
        }
        return;
    }
    uint32_t color = 0xff000000u | ((uint32_t)r << 16) | ((uint32_t)g << 8) | (uint32_t)b;
    uint32_t *px = pixels_of(d);
    for (int row = y; row < y + height; row++) {
        uint32_t *line = px + row * d->width + x;
        for (int col = 0; col < width; col++) line[col] = color;
    }
}

void osd_blit_565(struct osd *d, int x, int y, int w, int h, const uint16_t *src, int sw, int sh) {
    if (!src || sw <= 0 || sh <= 0 || w <= 0 || h <= 0) return;
    int x0 = x < 0 ? 0 : x, y0 = y < 0 ? 0 : y;
    int x1 = x + w, y1 = y + h;
    if (x1 > d->width) x1 = d->width;
    if (y1 > d->height) y1 = d->height;
    if (x1 <= x0 || y1 <= y0) return;

    /* Строки считаем в единицах самого буфера: uint16_t для RGB565 и uint32_t
     * для ARGB, иначе строки съезжают и картинка размазывается. */
    if (d->rgb565) {
        uint16_t *base = (uint16_t *)pixels_of(d);
        if (sw == w && sh == h) {
            size_t row_bytes = (size_t)(x1 - x0) * 2u;
            int sx0 = x0 - x;
            for (int row = y0; row < y1; row++) {
                const uint16_t *srow = src + (size_t)(row - y) * (size_t)sw + sx0;
                uint16_t *line = base + (size_t)row * (size_t)d->width + x0;
                memcpy(line, srow, row_bytes);
            }
            return;
        }
        for (int row = y0; row < y1; row++) {
            int sy = (int)((long)(row - y) * sh / h);
            if (sy >= sh) sy = sh - 1;
            const uint16_t *srow = src + (size_t)sy * (size_t)sw;
            uint16_t *line = base + (size_t)row * (size_t)d->width;
            for (int col = x0; col < x1; col++) {
                int sx = (int)((long)(col - x) * sw / w);
                if (sx >= sw) sx = sw - 1;
                line[col] = srow[sx];
            }
        }
        return;
    }

    uint32_t *base = (uint32_t *)pixels_of(d);
    for (int row = y0; row < y1; row++) {
        int sy = (int)((long)(row - y) * sh / h);
        if (sy >= sh) sy = sh - 1;
        const uint16_t *srow = src + (size_t)sy * (size_t)sw;
        uint32_t *line = base + (size_t)row * (size_t)d->width;
        for (int col = x0; col < x1; col++) {
            int sx = (int)((long)(col - x) * sw / w);
            if (sx >= sw) sx = sw - 1;
            uint16_t v = srow[sx];
            int r = (v >> 11) & 0x1f, g = (v >> 5) & 0x3f, b = v & 0x1f;
            r = (r << 3) | (r >> 2);
            g = (g << 2) | (g >> 4);
            b = (b << 3) | (b >> 2);
            line[col] = 0xff000000u | ((uint32_t)r << 16) | ((uint32_t)g << 8) | (uint32_t)b;
        }
    }
}

static const unsigned char *glyph_for(unsigned cp) {
    int lo = 0, hi = FONT8X16_COUNT - 1;
    while (lo <= hi) {
        int mid = (lo + hi) / 2;
        if (font8x16_cp[mid] == cp) return font8x16[mid];
        if (font8x16_cp[mid] < cp) lo = mid + 1;
        else hi = mid - 1;
    }
    return cp == '?' ? NULL : glyph_for('?');
}

/* 8x16 glyphs, scale = pixel size; a character advances 8 * scale */
void osd_text(struct osd *d, int x, int y, const char *text, int scale, int max_chars) {
    if (scale < 1) scale = 1;
    const unsigned char *c = (const unsigned char *)text;
    for (int i = 0; *c && (max_chars <= 0 || i < max_chars); i++, x += 8 * scale) {
        unsigned cp = *c++;
        if (cp >= 0x80) {
            int extra = 0;
            if ((cp & 0xe0) == 0xc0) { cp &= 0x1fu; extra = 1; }
            else if ((cp & 0xf0) == 0xe0) { cp &= 0x0fu; extra = 2; }
            else if ((cp & 0xf8) == 0xf0) { cp &= 0x07u; extra = 3; }
            else cp = '?';
            while (extra-- > 0 && (*c & 0xc0) == 0x80) cp = (cp << 6) | (*c++ & 0x3fu);
        }
        if (cp == ' ') continue;
        const unsigned char *glyph = glyph_for(cp);
        if (!glyph) continue;
        for (int row = 0; row < 16; row++) {
            unsigned bits = glyph[row];
            for (int col = 0; col < 8; col++) {
                if (bits & (0x80u >> col)) osd_fill(d, x + col * scale, y + row * scale, scale, scale, 235);
            }
        }
    }
}
