/* xreal-fb — puts the Oxigram window on the XREAL One Pro panel.
 *
 * The glasses have no display server: `pilot` owns the panel and the only way to
 * draw on it is the OSD video layer of the vendor stack. This program owns that
 * layer (the ABI below was reverse-engineered once, in xreal-plex/src/osd.c, and
 * is reused verbatim) and blits frames that the Rust client publishes into
 * /tmp/xreal-tg.fb.
 *
 * Why a separate process: the Rust side has to stay a static musl binary, and a
 * static binary cannot dlopen libdisplayservice. Keeping the display stack here,
 * in C, also keeps the risky part small and reviewable.
 *
 * Frame file (little-endian):
 *   0  u32 magic "GTW1"
 *   4  u32 seq      odd while being written, even when complete
 *   8  u32 w, h     picture size in pixels (already 2x)
 *  16  u32 stride   pixels per row
 *  20  u32 x, y     where the picture goes on the panel
 *  28  u32 panel_w, panel_h
 *  36  u32 reserved[7]
 *  64  RGB565 pixels
 */

#include <dlfcn.h>
#include <errno.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <fcntl.h>
#include <unistd.h>

/* ---- vendor display ABI (from xreal-plex/src/osd.h) ---- */

enum {
    OSD_WIDTH = 1920,
    OSD_HEIGHT = 1080,
    OSD_FORMAT_ARGB = 11,
    OSD_FORMAT_RGB565 = 2,
    OSD_MAX_BUFFERS = 3,
};

struct display_frame {
    uint32_t width, height, format, stride, size, block, pool;
    uint8_t driver_data0[0x5c - 0x1c];
    uint32_t plane_stride;
    uint8_t driver_data0b[0xf0 - 0x60];
    uint64_t phys_addr;
    uint8_t driver_data1[0x120 - 0xf8];
    uint32_t *pixels;
    uint8_t tail[0x2a8 - 0x128];
};

struct display_pool_config {
    uint64_t block_size;
    uint32_t block_count, remap_mode;
    char memory_zone[24];
};

_Static_assert(offsetof(struct display_frame, plane_stride) == 0x5c, "display stride ABI");
_Static_assert(offsetof(struct display_frame, phys_addr) == 0xf0, "display phys ABI");
_Static_assert(offsetof(struct display_frame, pixels) == 0x120, "display buffer ABI");
_Static_assert(sizeof(struct display_frame) == 0x2a8, "display frame ABI");
_Static_assert(sizeof(struct display_pool_config) == 40, "display pool ABI");

static const int layer_ids[] = {1, 17};

struct display {
    struct display_frame frames[OSD_MAX_BUFFERS];
    uint32_t *cached[OSD_MAX_BUFFERS];
    int num_buffers, allocated, enabled, current, pool;
    uint32_t frame_bytes;
    int (*destroy_pool)(int);
    int (*free_frame)(struct display_frame *);
    int (*disable_channel)(int, int);
    int (*disable_layer)(int);
    int (*send)(int, struct display_frame *);
    int (*munmap_cache)(void *, size_t);
    int (*flush_cache)(uint64_t, void *, uint32_t);
    int (*flush_cache_pa)(uint64_t, uint32_t);
};

static inline uint32_t *pixels_of(struct display *d) {
    return d->cached[d->current] ? d->cached[d->current] : d->frames[d->current].pixels;
}

static int display_open(struct display *d) {
    memset(d, 0, sizeof(*d));
    void *lib = dlopen("/lib/libdisplayservice.so", RTLD_NOW | RTLD_GLOBAL);
    if (!lib) {
        fprintf(stderr, "xreal-fb: cannot load libdisplayservice: %s\n", dlerror());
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
        fprintf(stderr, "xreal-fb: display API unavailable\n");
        return -1;
    }

    int can_vo_scale = (set_layer_attr && set_layer_pos && enable_layer && set_chn_attr && enable_chn);
    if (!can_vo_scale) {
        fprintf(stderr, "xreal-fb: no VO scaler path, refusing ARGB fallback\n");
        return -1;
    }

    uint32_t format = OSD_FORMAT_RGB565;
    uint32_t bpp = 2u;
    d->frame_bytes = (uint32_t)OSD_WIDTH * (uint32_t)OSD_HEIGHT * bpp;
    d->num_buffers = OSD_MAX_BUFFERS;

    struct display_pool_config cfg = {
        .block_size = d->frame_bytes, .block_count = (uint32_t)d->num_buffers};
    d->pool = create_pool(&cfg);
    while (d->pool < 0 && d->num_buffers > 2) {
        d->num_buffers--;
        cfg.block_count = (uint32_t)d->num_buffers;
        d->pool = create_pool(&cfg);
    }
    if (d->pool < 0) {
        fprintf(stderr, "xreal-fb: cannot create the buffer pool\n");
        return -1;
    }

    void *hal = dlopen("/usr/lib/libhal_sys.so", RTLD_LAZY | RTLD_GLOBAL);
    void *(*mmap_cache)(uint64_t, size_t) = NULL;
    if (hal) {
        mmap_cache = dlsym(hal, "ar_hal_sys_mmap_cache");
        d->munmap_cache = dlsym(hal, "ar_hal_sys_munmap");
        d->flush_cache = dlsym(hal, "ar_hal_sys_mmz_flush_cache");
        d->flush_cache_pa = dlsym(hal, "ar_hal_sys_mmz_flush_cache_pa");
    }

    for (int i = 0; i < d->num_buffers; i++) {
        struct display_frame *frame = &d->frames[i];
        *frame = (struct display_frame){
            .width = OSD_WIDTH, .height = OSD_HEIGHT, .format = format,
            .stride = OSD_WIDTH, .size = d->frame_bytes, .pool = (uint32_t)d->pool,
        };
        if (allocate(frame) != 0) {
            fprintf(stderr, "xreal-fb: cannot allocate a frame\n");
            return -1;
        }
        d->allocated++;
        frame->plane_stride = (((uint32_t)OSD_WIDTH * 2u) + 127u) & ~127u;
        if (!frame->pixels || frame->pixels == (void *)-1) {
            fprintf(stderr, "xreal-fb: cannot map the frame\n");
            return -1;
        }
        if (mmap_cache && d->munmap_cache && (d->flush_cache || d->flush_cache_pa) &&
            frame->phys_addr >= 0x33000000ULL && frame->phys_addr < 0x40000000ULL) {
            void *cached = mmap_cache(frame->phys_addr, d->frame_bytes);
            if (cached && cached != (void *)-1) d->cached[i] = (uint32_t *)cached;
        }
        /* Start black: the layer is opaque, whatever was there before is gone. */
        memset(d->cached[i] ? (void *)d->cached[i] : (void *)frame->pixels, 0, d->frame_bytes);
    }

    for (int eye = 0; eye < 2; eye++) {
        int layer = layer_ids[eye];
        uint8_t attr[0x68] = {0};
        uint32_t w = OSD_WIDTH, h = OSD_HEIGHT;
        float fps = 120.0f;
        uint32_t stride = ((w * bpp) + 127u) & ~127u;
        uint32_t one = 1;
        int32_t pos[2] = {0, 0};
        uint32_t chn[5] = {0, 0, 0, w, h};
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
            d->enabled++;
        } else {
            fprintf(stderr, "xreal-fb: VO setup eye %d failed: attr=%d pos=%d en=%d chn=%d ech=%d\n",
                    eye, r_attr, r_pos, r_en, r_chn, r_ech);
            return -1;
        }
    }

    printf("xreal-fb: ready %dx%d RGB565, buffers=%d\n", OSD_WIDTH, OSD_HEIGHT, d->num_buffers);
    fflush(stdout);
    return 0;
}

static void display_close(struct display *d) {
    for (int i = 0; i < d->enabled; i++) {
        if (d->disable_channel) d->disable_channel(layer_ids[i], 0);
        if (d->disable_layer) d->disable_layer(layer_ids[i]);
    }
    for (int i = 0; i < OSD_MAX_BUFFERS; i++) {
        if (d->cached[i] && d->munmap_cache) {
            d->munmap_cache(d->cached[i], d->frame_bytes);
            d->cached[i] = NULL;
        }
    }
    for (int i = 0; i < d->allocated; i++) d->free_frame(&d->frames[i]);
    if (d->pool >= 0 && d->destroy_pool) d->destroy_pool(d->pool);
}

static int display_present(struct display *d) {
    struct display_frame *frame = &d->frames[d->current];
    if (d->cached[d->current]) {
        int rc = -1;
        if (d->flush_cache) rc = d->flush_cache(frame->phys_addr, d->cached[d->current], d->frame_bytes);
        if (rc != 0 && d->flush_cache_pa) rc = d->flush_cache_pa(frame->phys_addr, d->frame_bytes);
    }
    int left = d->send(0, frame);
    int right = d->send(1, frame);
    if (left || right) return -1;
    /* The VO only picks up a frame when a different buffer arrives. */
    d->current = (d->current + 1) % d->num_buffers;
    return 0;
}

/* ---- the frame file ---- */

enum { HEADER = 64, MAGIC = 0x31575447u /* "GTW1" */ };

struct frame_header {
    uint32_t magic, seq, w, h, stride, x, y, panel_w, panel_h, reserved[7];
};

struct sink {
    int fd;
    uint8_t *map;
    size_t size;
    uint32_t last;
    uint32_t origin[2];   /* where the current picture sits */
    uint32_t size_px[2];
    int shown;
};

static const char *frame_path(void) {
    const char *path = getenv("XREAL_TG_FB");
    return path && *path ? path : "/tmp/xreal-tg.fb";
}

static int sink_open(struct sink *s) {
    const char *path = frame_path();
    memset(s, 0, sizeof(*s));
    s->fd = open(path, O_RDONLY);
    if (s->fd < 0) return -1;
    struct stat st;
    if (fstat(s->fd, &st) != 0 || st.st_size < HEADER) {
        close(s->fd);
        s->fd = -1;
        return -1;
    }
    if (st.st_size != (off_t)s->size) {
        if (s->map) munmap(s->map, s->size);
        s->map = mmap(NULL, (size_t)st.st_size, PROT_READ, MAP_SHARED, s->fd, 0);
        if (s->map == MAP_FAILED) {
            s->map = NULL;
            s->size = 0;
            close(s->fd);
            s->fd = -1;
            return -1;
        }
        s->size = (size_t)st.st_size;
    }
    return 0;
}

/* Blits the newest complete frame. Returns 1 when something was drawn. */
static int sink_draw(struct sink *s, struct display *d) {
    if (s->fd < 0 && sink_open(s) != 0) return 0;
    struct frame_header h;
    memcpy(&h, s->map, HEADER);
    if (h.magic != MAGIC || (h.seq & 1) || h.seq == s->last) return 0;
    if (h.w == 0 || h.h == 0 || h.w > OSD_WIDTH || h.h > OSD_HEIGHT) return 0;
    if (HEADER + (size_t)h.stride * h.h * 2 > s->size) return 0;
    if (h.x + h.w > OSD_WIDTH || h.y + h.h > OSD_HEIGHT) return 0;

    uint16_t *dst = (uint16_t *)pixels_of(d);
    const uint16_t *src = (const uint16_t *)(s->map + HEADER);

    /* A new size or place: wipe what the previous picture left behind. */
    if (!s->shown || s->origin[0] != h.x || s->origin[1] != h.y || s->size_px[0] != h.w ||
        s->size_px[1] != h.h) {
        memset(dst, 0, d->frame_bytes);
        s->origin[0] = h.x;
        s->origin[1] = h.y;
        s->size_px[0] = h.w;
        s->size_px[1] = h.h;
        s->shown = 1;
    }

    for (uint32_t row = 0; row < h.h; row++) {
        uint16_t *drow = dst + (size_t)(h.y + row) * OSD_WIDTH + h.x;
        memcpy(drow, src + (size_t)row * h.stride, (size_t)h.w * 2);
    }
    s->last = h.seq;
    return 1;
}

static volatile sig_atomic_t running = 1;

static void on_signal(int signal_number) {
    (void)signal_number;
    running = 0;
}

/* ---- control channel ----
 *
 * The client has to give the display layer up while the shell's on-screen
 * keyboard is on screen: the keyboard is drawn by the launcher, which owns the
 * same layers. "pause" releases them, "resume" takes them back and repaints the
 * last frame, "quit" ends this process.
 */

static const char *ctl_path(void) {
    const char *path = getenv("XREAL_FB_CTL");
    return path && *path ? path : "/tmp/xreal-fb.ctl";
}

static int ctl_open(void) {
    const char *path = ctl_path();
    /* O_RDWR: a FIFO opened read-only reports EOF as soon as the writer leaves. */
    int fd = open(path, O_RDWR | O_NONBLOCK);
    if (fd < 0 && errno == ENOENT) {
        if (mkfifo(path, 0o600) == 0) fd = open(path, O_RDWR | O_NONBLOCK);
    }
    return fd;
}

int main(void) {
    signal(SIGINT, on_signal);
    signal(SIGTERM, on_signal);

    struct display display;
    if (display_open(&display) != 0) return 1;

    struct sink sink;
    memset(&sink, 0, sizeof(sink));
    sink.fd = -1;
    sink_open(&sink);

    int ctl = ctl_open();
    if (ctl < 0) fprintf(stderr, "xreal-fb: no control channel, running full time\n");
    int paused = 0;
    char ctl_buf[256];
    size_t ctl_used = 0;

    struct timespec pause = {.tv_sec = 0, .tv_nsec = 8 * 1000 * 1000};
    while (running) {
        if (ctl >= 0) {
            ssize_t got = read(ctl, ctl_buf + ctl_used, sizeof(ctl_buf) - 1 - ctl_used);
            if (got > 0) {
                ctl_used += (size_t)got;
                ctl_buf[ctl_used] = '\0';
                char *line = ctl_buf;
                for (char *nl; (nl = strchr(line, '\n')) != NULL; line = nl + 1) {
                    *nl = '\0';
                    if (strcmp(line, "pause") == 0) {
                        if (!paused) {
                            display_close(&display);
                            paused = 1;
                            printf("xreal-fb: paused, layers released\n");
                            fflush(stdout);
                        }
                    } else if (strcmp(line, "resume") == 0) {
                        if (paused) {
                            if (display_open(&display) == 0) {
                                paused = 0;
                                /* Force the last frame to be drawn again. */
                                sink.last = 0;
                                sink.shown = 0;
                                printf("xreal-fb: resumed\n");
                                fflush(stdout);
                            } else {
                                fprintf(stderr, "xreal-fb: resume failed, retrying\n");
                            }
                        }
                    } else if (strcmp(line, "quit") == 0) {
                        running = 0;
                    }
                }
                size_t left = (size_t)(ctl_buf + ctl_used - line);
                memmove(ctl_buf, line, left);
                ctl_used = left;
            } else if (got < 0 && errno != EAGAIN && errno != EWOULDBLOCK) {
                close(ctl);
                ctl = -1;
            }
        }
        if (!paused && sink_draw(&sink, &display)) {
            if (display_present(&display) != 0) {
                fprintf(stderr, "xreal-fb: submit failed\n");
                break;
            }
        } else if (!paused && sink.fd < 0) {
            /* The client is not up yet (or restarted): wait for its file. */
            nanosleep(&pause, NULL);
        }
        nanosleep(&pause, NULL);
    }

    if (!paused) display_close(&display);
    if (sink.map) munmap(sink.map, sink.size);
    if (sink.fd >= 0) close(sink.fd);
    if (ctl >= 0) close(ctl);
    return 0;
}
