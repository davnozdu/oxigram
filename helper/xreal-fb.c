/* xreal-fb — puts the Oxigram window on the XREAL One Pro panel, receives
 * Bluetooth/phone remote & temple button events, brings up the shared keyboard
 * when asked, and hands videos off to xreal_miniplay.
 *
 * Frame file (little-endian):
 *   0  u32 magic "GTW1"
 *   4  u32 seq      odd while being written, even when complete
 *   8  u32 w, h     picture size in pixels (already 2x)
 *  16  u32 stride   pixels per row
 *  20  u32 x, y     where the picture goes on the panel
 *  28  u32 panel_w, panel_h
 *  36  u32 scale * 1000
 *  40  u32 top, bottom  rows changed since the previous frame (seq - 2)
 *  48  u32 reserved[4]
 *  64  RGB565 pixels
 *
 * Control FIFO (/tmp/xreal-fb.ctl, XREAL_FB_CTL):
 *   keyboard [title]   draw the shared keyboard, write result to answer file
 *   play <path>        release OSD, run xreal_miniplay on <path>, restore OSD
 *   quit               release the layer and exit
 *
 * Remote control:
 *   - Writes /tmp/xreal_kbd.active while active so xreal-launcher yields keys
 *     and xreal_rc_glass forwards raw D-pad codes (0xFF03..0xFF06) + MODE (373)
 *     + ALT (431) + UP/DOWN (103/108) over UDP 127.0.0.1:8770.
 *   - Grabs /dev/input/event0 so physical temple buttons work without duplicate
 *     injection from xreal_rc_glass.
 *   - Translates events into semantic navigation lines on /tmp/xreal-tg.keys:
 *       nav up | nav down | nav left | nav right
 *       nav ok | nav ok_long | nav back | nav menu | nav next | kb
 */

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <netinet/in.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "osd/osd.h"
#include "osd/keys.h"
#include "third_party/xreal-kbd/kbd.h"

/* ---- the frame file ---- */

enum { HEADER = 64, MAGIC = 0x31575447u /* "GTW1" */ };

struct frame_header {
    uint32_t magic, seq, w, h, stride, x, y, panel_w, panel_h, scale, top, bottom, reserved[4];
};

struct sink {
    int fd;
    uint8_t *map;
    size_t size;
    uint32_t last;
    uint32_t origin[2];
    uint32_t size_px[2];
    int shown;
    /* What each display buffer still lacks: the panel rows to copy, and whether
     * it holds something else altogether and has to be cleared first. */
    struct { uint32_t top, bottom; int clear; } stale[OSD_MAX_BUFFERS];
    uint32_t noted;             /* the frame already counted in `stale` */
    int flush_top, flush_bottom;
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

static const char *player_bin(void) {
    const char *path = getenv("XREAL_PLAYER_BIN");
    return path && *path ? path : "/usrdata/opt/packages/player/xreal_miniplay";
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

static uint16_t *osd_pixels(struct osd *d) {
    uint32_t *pixels = d->cached_pixels[d->current] ? d->cached_pixels[d->current]
                                                    : d->frames[d->current].pixels;
    return (uint16_t *)pixels;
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

    const uint16_t *src = (const uint16_t *)(s->map + HEADER);

    /* Another place or size, or something else was on screen meanwhile (the
     * keyboard, the player): every buffer starts over. */
    int moved = !s->shown || s->origin[0] != h.x || s->origin[1] != h.y ||
                s->size_px[0] != h.w || s->size_px[1] != h.h;
    s->origin[0] = h.x;
    s->origin[1] = h.y;
    s->size_px[0] = h.w;
    s->size_px[1] = h.h;
    s->shown = 1;

    /* The changed rows are only known relative to the frame just before. */
    if (moved || h.seq != s->noted) {
        uint32_t top = h.top, bottom = h.bottom;
        if (moved || h.seq != s->noted + 2 || top >= bottom || bottom > h.h) {
            top = 0;
            bottom = h.h;
        }
        for (int i = 0; i < d->num_buffers; i++) {
            if (moved) s->stale[i].clear = 1;
            if (s->stale[i].top >= s->stale[i].bottom) {
                s->stale[i].top = top;
                s->stale[i].bottom = bottom;
            } else {
                if (top < s->stale[i].top) s->stale[i].top = top;
                if (bottom > s->stale[i].bottom) s->stale[i].bottom = bottom;
            }
        }
        s->noted = h.seq;
    }

    uint16_t *dst = osd_pixels(d);
    int now = d->current, clear = s->stale[now].clear;
    uint32_t from = clear ? 0 : s->stale[now].top;
    uint32_t to = clear ? h.h : s->stale[now].bottom;
    if (to > h.h) to = h.h;
    if (clear) memset(dst, 0, d->frame_bytes);
    for (uint32_t row = from; row < to; row++) {
        uint16_t *drow = dst + (size_t)(h.y + row) * OSD_WIDTH + h.x;
        memcpy(drow, src + (size_t)row * h.stride, (size_t)h.w * 2);
    }
    s->flush_top = clear ? 0 : (int)(h.y + from);
    s->flush_bottom = clear ? d->height : (int)(h.y + to);
    /* The client may have started the next frame during the copy: leave `last`
     * alone and take the frame again rather than present a torn picture. */
    uint32_t seq_after;
    __sync_synchronize();
    memcpy(&seq_after, s->map + 4, sizeof(seq_after));
    if (seq_after != h.seq) return 0;
    s->last = h.seq;
    s->stale[now].top = s->stale[now].bottom = 0;
    s->stale[now].clear = 0;
    return 1;
}

/* ---- active flag (tells launcher & xreal_rc_glass we own D-pad & keys) ---- */

#define ACTIVE_FLAG "/tmp/xreal_kbd.active"

static void set_active_flag(int on) {
    if (!on) {
        unlink(ACTIVE_FLAG);
        return;
    }
    FILE *f = fopen(ACTIVE_FLAG, "w");
    if (f) {
        fprintf(f, "%d\n", (int)getpid());
        fclose(f);
    }
}

/* ---- remote UDP receiver (127.0.0.1:8770, fed by xreal_rc_glass) ---- */

#define RC_LOCAL_PORT 8770
#define RC_MAGIC      0x58524331u /* "XRC1" */

enum {
    RC_RIGHT = 0xFF03,
    RC_LEFT  = 0xFF04,
    RC_UP    = 0xFF05,
    RC_DOWN  = 0xFF06,
};

struct rc_packet {
    uint32_t magic;
    uint16_t code;
    uint16_t value;
};

static int rc_open(void) {
    int s = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (s < 0) return -1;
    int one = 1;
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));
    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_port = htons(RC_LOCAL_PORT);
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (bind(s, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        fprintf(stderr, "xreal-fb: bind 127.0.0.1:%d: %s\n", RC_LOCAL_PORT, strerror(errno));
        close(s);
        return -1;
    }
    fcntl(s, F_SETFL, fcntl(s, F_GETFL) | O_NONBLOCK);
    return s;
}

/* ---- frame dumps (tests) ---- */

static void write_bmp(const char *path, const uint16_t *pixels, int width, int height) {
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

/* ---- OSD blanking ---- */

static void blank_all(struct osd *d, uint16_t background) {
    for (int i = 0; i < d->num_buffers; i++) {
        uint16_t *pixels = osd_pixels(d);
        size_t count = (size_t)OSD_WIDTH * OSD_HEIGHT;
        for (size_t p = 0; p < count; p++) pixels[p] = background;
        if (osd_present(d) != 0) break;
    }
}

static volatile sig_atomic_t running = 1;

/* ---- keyboard handoff ---- */

static void run_keyboard(struct osd *d, struct sink *sink, int *temple_fd, int *rc_fd,
                         const char *title, const char *initial) {
    char text[96] = {0};
    if (initial && *initial) snprintf(text, sizeof(text), "%s", initial);

    /* Release our grab and UDP socket so kbd_run_ex owns them cleanly. */
    if (*rc_fd >= 0) {
        close(*rc_fd);
        *rc_fd = -1;
    }
    if (*temple_fd >= 0) {
        keys_ungrab(*temple_fd);
        close(*temple_fd);
        *temple_fd = -1;
    }

    blank_all(d, 0x0861);
    int kfd = keys_open();
    if (kfd >= 0) keys_grab(kfd);

    const char *dump_path = getenv("XREAL_FB_DUMP");
    pthread_t dumper = 0;
    struct dumper dumper_state = {.display = d, .path = dump_path, .stop = 0};
    if (dump_path && *dump_path) pthread_create(&dumper, NULL, dump_loop, &dumper_state);

    int ok = kbd_run_ex(d, kfd, title && *title ? title : "TEXT", "OK", text, sizeof(text));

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

    /* Reclaim remote & temple input and force a clean repaint. */
    set_active_flag(1);
    *temple_fd = keys_open();
    if (*temple_fd >= 0) keys_grab(*temple_fd);
    *rc_fd = rc_open();
    blank_all(d, 0x0000);
    sink->last = 0;
    sink->shown = 0;
}

/* ---- video playback handoff (xreal_miniplay) ---- */

static void run_player(struct osd *d, struct sink *sink, int *temple_fd, int *rc_fd,
                       const char *media_path) {
    if (!media_path || !*media_path) return;
    printf("xreal-fb: play %s\n", media_path);

    /* Release OSD layer, evdev grab, UDP 8770, and active flag so xreal_miniplay
     * gets full display + remote seek/pause control. */
    if (*rc_fd >= 0) {
        close(*rc_fd);
        *rc_fd = -1;
    }
    if (*temple_fd >= 0) {
        keys_ungrab(*temple_fd);
        close(*temple_fd);
        *temple_fd = -1;
    }
    set_active_flag(0);
    osd_close(d);

    pid_t pid = fork();
    if (pid == 0) {
        const char *bin = player_bin();
        execl(bin, "xreal_miniplay", "--hwdecode", media_path, (char *)NULL);
        fprintf(stderr, "xreal-fb: exec %s failed: %s\n", bin, strerror(errno));
        _exit(127);
    } else if (pid > 0) {
        int status = 0;
        while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {}
    }

    /* Restore OSD and input for Telegram. */
    int opened = -1;
    for (int i = 0; i < 20 && running && (opened = osd_open(d, 1)) != 0; i++) usleep(100 * 1000);
    if (opened != 0) {
        fprintf(stderr, "xreal-fb: failed to reopen OSD after player\n");
        running = 0;
        return;
    }
    blank_all(d, 0x0000);
    set_active_flag(1);
    *temple_fd = keys_open();
    if (*temple_fd >= 0) keys_grab(*temple_fd);
    *rc_fd = rc_open();
    sink->last = 0;
    sink->shown = 0;
}

/* ---- input translation ---- */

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

/* ---- buttons ----
 *
 * The remote (UDP) and the temples (event0) end up in the same place:
 *
 *   + / -  or D-pad     up / down; held: repeats
 *   X      or OK        tap: OK          held 550 ms: message / chat menu
 *   ALT    or Back      tap: back        held 650 ms: next unread chat / folder
 *                       double tap: side menu
 *
 * The temple keys have no autorepeat of their own (EV_REP is not set on
 * gpio-keys), so holding + or - is repeated here.
 */
enum { OK_HOLD_MS = 550, BACK_HOLD_MS = 650, DOUBLE_MS = 220, REPEAT_DELAY_MS = 450, REPEAT_MS = 160 };

static long ok_press_at = 0;
static int ok_long_fired = 0;
static long back_press_at = 0;
static long pending_back_at = 0;
static int back_long_fired = 0;

static int temple_held = 0;     /* KEY_CODE_UP / KEY_CODE_DOWN while down */
static long temple_next_at = 0; /* when the next repeat is due */

/* Forget half-finished presses: the player or the keyboard had the buttons. */
static void input_reset(void) {
    ok_press_at = back_press_at = pending_back_at = 0;
    ok_long_fired = back_long_fired = 0;
    temple_held = 0;
}

static int keylog_on(void) {
    const char *keylog = getenv("XREAL_FB_KEYLOG");
    return keylog && *keylog && strcmp(keylog, "0") != 0;
}

static void handle_key(uint16_t code, uint16_t value) {
    long now = now_ms();
    int down = value == 1 || value == 2;

    switch (code) {
        case RC_UP:
        case KEY_CODE_UP:
            if (down) send_input("nav up\n");
            break;
        case RC_DOWN:
        case KEY_CODE_DOWN:
            if (down) send_input("nav down\n");
            break;
        case RC_LEFT:
            if (down) send_input("nav left\n");
            break;
        case RC_RIGHT:
            if (down) send_input("nav right\n");
            break;
        case KEY_CODE_MODE:
            if (value == 1) {
                ok_press_at = now;
                ok_long_fired = 0;
            } else if (value == 0) {
                if (ok_press_at != 0 && !ok_long_fired) send_input("nav ok\n");
                ok_press_at = 0;
                ok_long_fired = 0;
            }
            break;
        case KEY_CODE_ALT:
            if (value == 1) {
                if (pending_back_at != 0 && now <= pending_back_at) {
                    pending_back_at = 0;
                    back_press_at = 0;
                    back_long_fired = 1;
                    send_input("nav menu\n");
                } else {
                    back_press_at = now;
                    back_long_fired = 0;
                }
            } else if (value == 0) {
                if (back_press_at != 0 && !back_long_fired) pending_back_at = now + DOUBLE_MS;
                back_press_at = 0;
            }
            break;
        default:
            break;
    }
}

/* xreal_rc_glass sends the four button codes twice: written into event0 and as a
 * UDP copy for kernels that refuse the write under our grab. This one does not,
 * so with event0 open the copy would be a second press. The D-pad comes by UDP
 * only. */
static void poll_rc(int rc_fd, int have_buttons) {
    if (rc_fd < 0) return;
    struct rc_packet pkt;
    while (recv(rc_fd, &pkt, sizeof(pkt), 0) == (ssize_t)sizeof(pkt)) {
        if (ntohl(pkt.magic) != RC_MAGIC) continue;
        if (keylog_on()) printf("rc: code=0x%x value=%u\n", ntohs(pkt.code), ntohs(pkt.value));
        uint16_t code = ntohs(pkt.code);
        if (have_buttons && code < 0xFF00) continue;
        handle_key(code, ntohs(pkt.value));
    }
}

static void poll_temple(int fd) {
    if (fd < 0) return;
    struct input_event event;
    while (read(fd, &event, sizeof(event)) == (ssize_t)sizeof(event)) {
        if (event.type != EV_KEY) continue;
        if (keylog_on()) printf("temple: code=%d value=%d\n", event.code, event.value);
        if (event.code == KEY_CODE_UP || event.code == KEY_CODE_DOWN) {
            if (event.value == 1) {
                temple_held = event.code;
                temple_next_at = now_ms() + REPEAT_DELAY_MS;
            } else if (event.value == 0 && temple_held == event.code) {
                temple_held = 0;
            } else {
                continue;
            }
        }
        handle_key(event.code, (uint16_t)event.value);
    }
}

static void input_tick(void) {
    long now = now_ms();
    if (temple_held && now >= temple_next_at) {
        temple_next_at = now + REPEAT_MS;
        handle_key((uint16_t)temple_held, 2);
    }
    if (ok_press_at != 0 && !ok_long_fired && now - ok_press_at >= OK_HOLD_MS) {
        ok_long_fired = 1;
        send_input("nav ok_long\n");
    }
    if (back_press_at != 0 && !back_long_fired && now - back_press_at >= BACK_HOLD_MS) {
        back_long_fired = 1;
        pending_back_at = 0;
        send_input("nav next\n");
    }
    if (pending_back_at != 0 && now >= pending_back_at) {
        pending_back_at = 0;
        send_input("nav back\n");
    }
}

static void on_signal(int signal_number) {
    (void)signal_number;
    running = 0;
}

static int ctl_open(void) {
    const char *path = ctl_path();
    int fd = open(path, O_RDWR | O_NONBLOCK);
    if (fd < 0 && errno == ENOENT && mkfifo(path, 0600) == 0) {
        fd = open(path, O_RDWR | O_NONBLOCK);
    }
    return fd;
}

int main(void) {
    signal(SIGINT, on_signal);
    signal(SIGTERM, on_signal);
    setvbuf(stdout, NULL, _IONBF, 0);

    struct osd display;
    if (osd_open(&display, 1) != 0) {
        fprintf(stderr, "xreal-fb: cannot open the OSD layer\n");
        return 1;
    }
    blank_all(&display, 0x0000);
    printf("xreal-fb: ready %dx%d RGB565, buffers=%d\n", display.width, display.height,
           display.num_buffers);

    set_active_flag(1);

    struct sink sink;
    memset(&sink, 0, sizeof(sink));
    sink.fd = -1;
    sink_open(&sink);

    int ctl = ctl_open();
    if (ctl < 0) fprintf(stderr, "xreal-fb: no control channel\n");

    int temple = keys_open();
    if (temple >= 0) keys_grab(temple);
    int rc_fd = rc_open();
    printf("xreal-fb: temple=%d rc_udp=%d\n", temple, rc_fd);

    char ctl_buf[1024];
    size_t ctl_used = 0;

    struct timespec tick = {.tv_sec = 0, .tv_nsec = 8 * 1000 * 1000};
    while (running) {
        poll_rc(rc_fd, temple >= 0);
        poll_temple(temple);
        input_tick();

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
                        run_keyboard(&display, &sink, &temple, &rc_fd, title, "");
                        input_reset();
                    } else if (strncmp(line, "play ", 5) == 0) {
                        const char *media = line + 5;
                        while (*media == ' ') media++;
                        run_player(&display, &sink, &temple, &rc_fd, media);
                        input_reset();
                        /* A second press while the player was starting must not
                         * play the same thing again. */
                        while (read(ctl, ctl_buf, sizeof(ctl_buf)) > 0) {}
                        nl[1] = '\0';
                        ctl_used = (size_t)(nl + 1 - ctl_buf);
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
            if (osd_present_rows(&display, sink.flush_top, sink.flush_bottom) != 0) {
                fprintf(stderr, "xreal-fb: submit failed\n");
                break;
            }
        } else if (sink.fd < 0) {
            nanosleep(&tick, NULL);
        }
        nanosleep(&tick, NULL);
    }

    set_active_flag(0);
    if (temple >= 0) {
        keys_ungrab(temple);
        close(temple);
    }
    if (rc_fd >= 0) close(rc_fd);
    osd_close(&display);
    if (sink.map) munmap(sink.map, sink.size);
    if (sink.fd >= 0) close(sink.fd);
    if (ctl >= 0) close(ctl);
    /* Not `return`: the vendor display library's exit destructor destroys a
     * condition variable its own callback thread still waits on, and hangs for
     * ever - with the launcher waiting for us in front of a dark screen. */
    fflush(NULL);
    _exit(0);
}
