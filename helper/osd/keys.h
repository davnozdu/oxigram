#ifndef XREAL_KEYS_H
#define XREAL_KEYS_H

/* Key codes on the One Pro temple buttons (measured, same as the player). */
enum {
    KEY_CODE_MODE = 373,   /* center button: OK / gesture source */
    KEY_CODE_UP = 103,     /* "+" */
    KEY_CODE_DOWN = 108,   /* "-" */
    KEY_CODE_ALT = 431,    /* second button */
};

/* Opens /dev/input/event0 read-only WITHOUT grabbing: EVIOCGKEY still reports
 * the live key state even while another process (the player) holds EVIOCGRAB. */
int keys_open(void);
/* Exclusive grab for menu input; releases on keys_ungrab/close. */
int keys_grab(int fd);
void keys_ungrab(int fd);
/* 1 = pressed, 0 = released, -1 = error */
int keys_is_down(int fd, int code);

#endif
