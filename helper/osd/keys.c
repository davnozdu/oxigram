#include "keys.h"

#include <fcntl.h>
#include <linux/input.h>
#include <stdint.h>
#include <sys/ioctl.h>
#include <unistd.h>

int keys_open(void) {
    return open("/dev/input/event0", O_RDONLY | O_NONBLOCK);
}

int keys_grab(int fd) {
    if (fd < 0) return -1;
    return ioctl(fd, EVIOCGRAB, 1);
}

void keys_ungrab(int fd) {
    if (fd >= 0) ioctl(fd, EVIOCGRAB, 0);
}

int keys_is_down(int fd, int code) {
    uint8_t keys[KEY_MAX / 8 + 1] = {0};
    if (fd < 0) return -1;
    if (ioctl(fd, EVIOCGKEY(sizeof(keys)), keys) < 0) return -1;
    return !!(keys[code / 8] & (1u << (code % 8)));
}
