/* xreal-fb — puts the Oxigram window on the XREAL One Pro panel, and brings up
 * the shared keyboard when the client asks for text.
 *
 * The glasses have no display server: `pilot` owns the panel and the only way to
 * draw on it is the OSD video layer of the vendor stack. This program owns that
 * layer and blits frames that the Rust client publishes into
 * /tmp/xreal-tg.fb. It also carries the shared on-screen keyboard — submodule
 * davnozdu/xreal-kbd, the same `kbd.c` the launcher, the player and the file
 * manager use — because that keyboard needs the same layer and the same
 * /dev/input/event0.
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
 *
 * Control FIFO (/tmp/xreal-fb.ctl, XREAL_FB_CTL):
 *   keyboard [title]   draw the keyboard, write what was typed to the answer file
 *   quit               release the layer and exit
 *
 * The answer file (XREAL_KB_ANSWER, /tmp/xreal-tg.kb) holds one line: the text,
 * or an empty line when the keyboard was cancelled.
 */

#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <linux/input.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#include "osd/osd.h"
#include "osd/keys.h"
#include "third_party/xreal-kbd/kbd.h"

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

static const char *answer_path(void) {
    const char *path = getenv("XREAL_KB_ANSWER");
    return path && *path ? path : "/tmp/xreal-tg.kb";
}

static const char *ctl_path(void) {
    const char *path = getenv("XREAL_FB_CTL");
    return path && *path ? path : "/tmp/xreal-fb.ctl";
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

/* osd.c keeps its own accessor private; the fields are public, so the same
 * three lines live here. */
static uint16_t *osd_pixels(struct osd *d) {
    uint32_t *pixels = d->cached_pixels[d->current] ? d->cached_pixels[d->current]
                                                    : d->frames[d->current].pixels;
    return (uint16_t *)pixels;
}

/* ---- the pointer ----
 *
 * There is no display server and no touch panel, so the UI cannot be driven by
 * focus alone: the two temple buttons move a ring over the picture and a long
 * press clicks where it stands. The client gets the same "move"/"click" lines a
 * mouse would produce, in logical pixels, so it does not know the difference.
 */
static int cursor_x = -1, cursor_y = -1;
static float cursor_scale = 2.0f;

static void cursor_reset(uint32_t w, uint32_t h) {
    if (cursor_x < 0 || (uint32_t)cursor_x >= w || (uint32_t)cursor_y >= h) {
        cursor_x = (int)(w / 4);
        cursor_y = (int)(h / 2);
    }
}

static uint16_t rgb565(uint8_t r, uint8_t g, uint8_t b) {
    return (uint16_t)(((r & 0xF8) << 8) | ((g & 0xFC) << 3) | (b >> 3));
}

/* A ring with a dark core: white alone disappears on the light chat bubbles,
 * black alone disappears on the dark theme. */
static void cursor_draw(uint16_t *dst, int ox, int oy) {
    if (cursor_x < 0) return;
    int cx = ox + cursor_x, cy = oy + cursor_y;
    for (int dy = -9; dy <= 9; dy++) {
        for (int dx = -9; dx <= 9; dx++) {
            int r2 = dx * dx + dy * dy;
            if (r2 > 81) continue;
            int x = cx + dx, y = cy + dy;
            if (x < 0 || y < 0 || x >= OSD_WIDTH || y >= OSD_HEIGHT) continue;
            uint16_t colour;
            if (r2 >= 49) {
                colour = rgb565(255, 255, 255);
            } else if (r2 >= 25) {
                colour = rgb565(0, 0, 0);
            } else {
                colour = rgb565(255, 210, 0);
            }
            dst[(size_t)y * OSD_WIDTH + (size_t)x] = colour;
        }
    }
}

/* Blits the newest complete frame. Returns 1 when something was drawn. */
static int sink_draw(struct sink *s, struct osd *d) {
    if (s->fd < 0 && sink_open(s) != 0) return 0;
    struct frame_header h;
    memcpy(&h, s->map, HEADER);
    if (h.magic != MAGIC || (h.seq & 1) || h.seq == s->last) return 0;
    if (h.w == 0 || h.h == 0 || h.w > OSD_WIDTH || h.h > OSD_HEIGHT) return 0;
    if (HEADER + (size_t)h.stride * h.h * 2 > s->size) return 0;
    if (h.x + h.w > OSD_WIDTH || h.y + h.h > OSD_HEIGHT) return 0;

    uint16_t *dst = osd_pixels(d);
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
    /* reserved[0] carries the layout scale * 1000: the picture is in physical
     * pixels, the client reads the pointer in logical ones. */
    if (h.reserved[0] >= 1000 && h.reserved[0] <= 4000) cursor_scale = (float)h.reserved[0] / 1000.0f;
    cursor_reset(h.w, h.h);
    cursor_draw(dst, (int)h.x, (int)h.y);
    return 1;
}

/* ---- frame dumps (tests) ----
 *
 * With XREAL_FB_DUMP set, the picture is written to a BMP now and then. While
 * the keyboard is up it is the only way to see what it drew: the OSD buffer is
 * write-only as far as the rest of the system is concerned.
 */

static void write_bmp(const char *path, const uint16_t *pixels, int width, int height) {
    /* Through a temporary name: a dump that is being taken while somebody pulls
     * it must not look like a half-drawn screen. */
    char temporary[512];
    snprintf(temporary, sizeof(temporary), "%s.tmp", path);
    FILE *file = fopen(temporary, "wb");
    if (!file) return;
    int row = (width * 3 + 3) & ~3;
    uint32_t size = 54u + (uint32_t)row * (uint32_t)height;
    uint8_t header[54] = {0};
    header[0] = 'B';
    header[1] = 'M';
    memcpy(header + 2, &size, 4);
    uint32_t offset = 54, info = 40;
    int32_t w = width, h = height;
    uint16_t planes = 1, bpp = 24;
    memcpy(header + 10, &offset, 4);
    memcpy(header + 14, &info, 4);
    memcpy(header + 18, &w, 4);
    memcpy(header + 22, &h, 4);
    memcpy(header + 26, &planes, 2);
    memcpy(header + 28, &bpp, 2);
    fwrite(header, 1, sizeof(header), file);
    uint8_t *line = calloc(1, (size_t)row);
    if (!line) {
        fclose(file);
        return;
    }
    for (int y = height - 1; y >= 0; y--) {
        const uint16_t *src = pixels + (size_t)y * (size_t)width;
        for (int x = 0; x < width; x++) {
            uint16_t v = src[x];
            uint8_t r = (v >> 11) & 0x1f, g = (v >> 5) & 0x3f, b = v & 0x1f;
            line[x * 3 + 0] = (uint8_t)((b << 3) | (b >> 2));
            line[x * 3 + 1] = (uint8_t)((g << 2) | (g >> 4));
            line[x * 3 + 2] = (uint8_t)((r << 3) | (r >> 2));
        }
        fwrite(line, 1, (size_t)row, file);
    }
    free(line);
    fclose(file);
    rename(temporary, path);
}

struct dumper {
    struct osd *display;
    const char *path;
    volatile int stop;
};

static uint16_t *osd_pixels_at(struct osd *d, int index) {
    uint32_t *pixels = d->cached_pixels[index] ? d->cached_pixels[index] : d->frames[index].pixels;
    return (uint16_t *)pixels;
}

/* osd_present advances `current` after sending a frame, so the picture that is
 * on screen is not the one `current` points at — take the busiest buffer. */
static void *dump_loop(void *arg) {
    struct dumper *dumper = arg;
    while (!dumper->stop) {
        struct osd *d = dumper->display;
        int best = -1;
        size_t best_score = 0;
        for (int i = 0; i < d->num_buffers; i++) {
            const uint16_t *pixels = osd_pixels_at(d, i);
            size_t score = 0;
            for (size_t p = 0; p < (size_t)OSD_WIDTH * OSD_HEIGHT; p += 997) score += pixels[p] != 0;
            if (score > best_score) {
                best_score = score;
                best = i;
            }
        }
        if (best >= 0) write_bmp(dumper->path, osd_pixels_at(d, best), OSD_WIDTH, OSD_HEIGHT);
        struct timespec nap = {.tv_sec = 0, .tv_nsec = 700 * 1000 * 1000};
        nanosleep(&nap, NULL);
    }
    return NULL;
}

/* ---- the keyboard ---- */

/* The OSD layer is triple buffered and the panel shows the buffers we are not
 * drawing into. Filling only the current one leaves the other two holding the
 * client's picture, and the screen then blinks between the keyboard and that
 * picture. Presenting a filled frame three times puts the same background in
 * every buffer before the keyboard starts drawing. */
static void blank_all(struct osd *d) {
    const uint16_t background = 0x0861; /* the keyboard's own dark grey */
    for (int i = 0; i < d->num_buffers; i++) {
        uint16_t *pixels = osd_pixels(d);
        size_t count = (size_t)OSD_WIDTH * OSD_HEIGHT;
        for (size_t p = 0; p < count; p++) pixels[p] = background;
        if (osd_present(d) != 0) break;
    }
}

/* Declared here because the keyboard starts the logger; defined below. */
static volatile int logging_keys;
static void *keylog_loop(void *arg);

/* Draws the shared keyboard over our picture and hands the text back through the
 * answer file. The keyboard owns event0 while it runs (temple buttons, AirMouse)
 * and draws into the same buffer, so nothing else may touch the screen meanwhile:
 * `sink` is reset afterwards to force a full repaint of our own frame. */
static void run_keyboard(struct osd *d, struct sink *sink, const char *title, const char *initial) {
    char text[96] = {0};
    if (initial && *initial) snprintf(text, sizeof(text), "%s", initial);

    blank_all(d);
    int kfd = keys_open();
    int grabbed = kfd >= 0 ? keys_grab(kfd) : -1;
    printf("keyboard: kfd=%d grabbed=%d\n", kfd, grabbed);

    const char *keylog = getenv("XREAL_FB_KEYLOG");
    pthread_t keylogger = 0;
    if (keylog && *keylog) {
        logging_keys = 1;
        pthread_create(&keylogger, NULL, keylog_loop, NULL);
    }

    /* A dump of the keyboard while it is open, for tests only. */
    const char *dump_path = getenv("XREAL_FB_DUMP");
    pthread_t dumper = 0;
    struct dumper dumper_state = {.display = d, .path = dump_path, .stop = 0};
    if (dump_path && *dump_path) pthread_create(&dumper, NULL, dump_loop, &dumper_state);

    int ok = kbd_run_ex(d, kfd, title && *title ? title : "TEXT", "OK", text, sizeof(text));

    if (keylogger) {
        logging_keys = 0;
        pthread_join(keylogger, NULL);
    }
    if (dumper) {
        dumper_state.stop = 1;
        pthread_join(dumper, NULL);
    }
    if (kfd >= 0) {
        keys_ungrab(kfd);
        close(kfd);
    }

    FILE *file = fopen(answer_path(), "w");
    if (file) {
        fprintf(file, "%s\n", ok ? text : "");
        fclose(file);
    }
    sink->last = 0;
    sink->shown = 0;
}

/* ---- key logging (tests) ----
 *
 * evdev copies every event to each reader, so a second descriptor without a grab
 * shows exactly what the keyboard receives. XREAL_FB_KEYLOG=1 turns it on.
 */
static void *keylog_loop(void *arg) {
    (void)arg;
    int fd = keys_open();
    if (fd < 0) return NULL;
    struct input_event event;
    while (logging_keys) {
        ssize_t got = read(fd, &event, sizeof(event));
        if (got != (ssize_t)sizeof(event)) {
            struct timespec nap = {.tv_sec = 0, .tv_nsec = 100 * 1000 * 1000};
            nanosleep(&nap, NULL);
            continue;
        }
        printf("keylog: code=%d value=%d\n", event.code, event.value);
    }
    close(fd);
    return NULL;
}

static volatile sig_atomic_t running = 1;

/* ---- the double tap ----
 *
 * The keyboard is not opened by focus any more: it costs a redraw loop and a grab
 * on event0, so it appears on a double tap of the right temple button (431) and
 * is gone the moment it is confirmed or cancelled. Detection happens here because
 * this process is the one that can read event0; the client only hears "kb".
 */
static void send_input(const char *command) {
    const char *path = getenv("XREAL_TG_IN");
    if (!path || !*path) path = "/tmp/xreal-tg.keys";
    int fd = open(path, O_WRONLY | O_NONBLOCK);
    if (fd < 0) return;
    ssize_t ignored = write(fd, command, strlen(command));
    (void)ignored;
    close(fd);
}

static long now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (long)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

/* ---- the two temple buttons ----
 *
 * Only 103 (up) and 108 (down) ever reach this process: 373 and 431 are in the
 * device's key bitmap but the firmware never delivers them here, so the whole
 * navigation is built on two buttons and timing.
 *
 *   tap            move the ring one step (260 ms is held back so that the
 *                  second tap of a double tap does not move it twice)
 *   hold >= 700 ms click where the ring stands
 *   double tap     the keyboard
 */
static int pressed_code;
static long press_at;
static int pending_dir;
static long pending_at;
static long last_press;

static void send_pointer(const char *what) {
    char line[64];
    snprintf(line, sizeof(line), "%s %d %d\n", what, (int)(cursor_x / cursor_scale),
             (int)(cursor_y / cursor_scale));
    send_input(line);
}

static void pointer_step(int direction) {
    int step = (int)(60.0f * cursor_scale);
    cursor_y += direction * step;
    if (cursor_y < 20) cursor_y = 20;
    if (cursor_y > OSD_HEIGHT - 20) cursor_y = OSD_HEIGHT - 20;
    send_pointer("move");
}

static void watch_temple(int fd, long *last_tap) {
    struct input_event event;
    const char *keylog = getenv("XREAL_FB_KEYLOG");
    while (fd >= 0 && read(fd, &event, sizeof(event)) == (ssize_t)sizeof(event)) {
        if (keylog && *keylog && event.type == EV_KEY) {
            printf("temple: code=%d value=%d\n", event.code, event.value);
            fflush(stdout);
        }
        if (event.type != EV_KEY) continue;
        long now = now_ms();
        if (event.value == 1) {
            if (last_press != 0 && now - last_press <= 500) {
                /* the second half of a double tap: the keyboard, and the step that
                 * the first tap armed is cancelled */
                last_press = 0;
                *last_tap = 0;
                pending_at = 0;
                pending_dir = 0;
                pressed_code = 0;
                send_input("kb\n");
            } else {
                last_press = now;
                *last_tap = now;
                pressed_code = event.code;
                press_at = now;
            }
        } else if (event.value == 0 && pressed_code == event.code) {
            long held = now - press_at;
            if (held >= 700) {
                send_pointer("click");
            } else {
                pending_dir = (event.code == 103) ? -1 : (event.code == 108) ? 1 : 0;
                pending_at = pending_dir ? now + 260 : 0;
            }
            pressed_code = 0;
        }
    }
}

/* Runs between reads: the delayed step, once it is clear no second tap came. */
static void watch_temple_tick(void) {
    if (pending_at != 0 && now_ms() >= pending_at) {
        if (pending_dir) pointer_step(pending_dir);
        pending_at = 0;
        pending_dir = 0;
    }
}

static void on_signal(int signal_number) {
    (void)signal_number;
    running = 0;
}

static int ctl_open(void) {
    const char *path = ctl_path();
    /* O_RDWR: a FIFO opened read-only reports EOF as soon as the writer leaves. */
    int fd = open(path, O_RDWR | O_NONBLOCK);
    if (fd < 0 && errno == ENOENT && mkfifo(path, 0o600) == 0) {
        fd = open(path, O_RDWR | O_NONBLOCK);
    }
    return fd;
}

int main(void) {
    signal(SIGINT, on_signal);
    signal(SIGTERM, on_signal);
    /* A crash or a kill must not swallow the diagnostics the vendor stack prints. */
    setvbuf(stdout, NULL, _IONBF, 0);

    struct osd display;
    if (osd_open(&display, 1) != 0) {
        fprintf(stderr, "xreal-fb: cannot open the OSD layer\n");
        return 1;
    }
    printf("xreal-fb: ready %dx%d RGB565, buffers=%d\n", display.width, display.height,
           display.num_buffers);
    fflush(stdout);

    struct sink sink;
    memset(&sink, 0, sizeof(sink));
    sink.fd = -1;
    sink_open(&sink);

    int ctl = ctl_open();
    if (ctl < 0) fprintf(stderr, "xreal-fb: no control channel, keyboard disabled\n");

    /* Read-only and without a grab: the launcher keeps working, and a double tap
     * on the right temple button asks the client for the keyboard. */
    int temple = keys_open();
    long last_tap = 0;
    printf("temple: fd=%d\n", temple);
    char ctl_buf[256];
    size_t ctl_used = 0;

    struct timespec tick = {.tv_sec = 0, .tv_nsec = 8 * 1000 * 1000};
    while (running) {
        watch_temple(temple, &last_tap);
        watch_temple_tick();
        if (ctl >= 0) {
            ssize_t got = read(ctl, ctl_buf + ctl_used, sizeof(ctl_buf) - 1 - ctl_used);
            if (got > 0) {
                ctl_used += (size_t)got;
                ctl_buf[ctl_used] = '\0';
                char *line = ctl_buf;
                for (char *nl; (nl = strchr(line, '\n')) != NULL; line = nl + 1) {
                    *nl = '\0';
                    if (strcmp(line, "quit") == 0) {
                        running = 0;
                    } else if (strncmp(line, "keyboard", 8) == 0) {
                        const char *title = line + 8;
                        while (*title == ' ') title++;
                        run_keyboard(&display, &sink, title, "");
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
        if (sink_draw(&sink, &display)) {
            if (osd_present(&display) != 0) {
                fprintf(stderr, "xreal-fb: submit failed\n");
                break;
            }
        } else if (sink.fd < 0) {
            /* The client is not up yet (or restarted): wait for its file. */
            nanosleep(&tick, NULL);
        }
        nanosleep(&tick, NULL);
    }

    osd_close(&display);
    if (sink.map) munmap(sink.map, sink.size);
    if (sink.fd >= 0) close(sink.fd);
    if (ctl >= 0) close(ctl);
    if (temple >= 0) close(temple);
    return 0;
}
