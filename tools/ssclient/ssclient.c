/* SPDX-License-Identifier: MIT */
/*
 * ssclient: test client for Libre's audio-focus service on the LS9 (Android 4.0).
 *
 * Looks up the Binder service "libre.sourceswitch" (interface libre.ISourceSwitch),
 * requests the audio output with PlayMySource(listener, source), logs every
 * callback on its own listener (libre.ISourceSwitchListener), answers a stop
 * callback with NotifyPlaybackStopped, and releases with DisconnectMySource.
 *
 * Usage: ssclient [source=31] [hold_seconds=20] [tone|hold]
 * It plays no audio. Uses AOSP's servicemanager binder.c (Apache-2.0), patched.
 */
#include <errno.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>

#include "binder.h"
#include <math.h>
#include <tinyalsa/asoundlib.h>

extern binder_handler g_nested_handler;
int binder_parse(struct binder_state *bs, struct binder_io *bio,
                 uint32_t *ptr, uint32_t size, binder_handler func);
int binder_write(struct binder_state *bs, void *data, unsigned len);

struct binder_state_pub { int fd; };  /* binder_state starts with the fd */

static uint32_t g_listener_token;      /* address = our local Binder object */
static volatile int g_stop_requested;
static volatile int g_play_event;   /* 0 none, 1 play, 2 pause */
static struct timespec g_t0;

static double now(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (t.tv_sec - g_t0.tv_sec) + (t.tv_nsec - g_t0.tv_nsec) / 1e9;
}

static void narrow(const uint16_t *s, uint32_t n, char *out, size_t cap)
{
    size_t i;
    for (i = 0; s && i < n && i + 1 < cap; i++) out[i] = (s[i] < 128) ? (char)s[i] : '?';
    out[i] = 0;
}

/* Parcel::readCString: NUL-terminated bytes, padded to 4 */
static const char *get_cstring(struct binder_io *bio)
{
    const char *s = bio->data;
    size_t n = strnlen(s, bio->data_avail);
    size_t adv = (n + 4) & ~3u;
    if (n >= bio->data_avail || adv > bio->data_avail) return "(bad string)";
    bio->data += adv;
    bio->data_avail -= adv;
    return s;
}

static int listener(struct binder_state *bs, struct binder_txn *txn,
                    struct binder_io *msg, struct binder_io *reply)
{
    uint32_t len = 0;
    char desc[96];
    (void)bs; (void)reply;
    if (txn->code == 0x5f4e5446) {           /* INTERFACE_TRANSACTION ('_NTF') */
        bio_put_string16_x(reply, "libre.ISourceSwitchListener");
        printf("%7.3f callback INTERFACE query\n", now());
        return 0;
    }
    (void)len;                                /* no interface token on this interface */
    snprintf(desc, sizeof desc, "%u data bytes", (unsigned)msg->data_avail);
    printf("%7.3f callback code %u flags 0x%x from pid %d (%s)", now(),
           txn->code, txn->flags, (int)txn->sender_pid, desc);
    switch (txn->code) {
    case 1:
        printf(" -> STOP\n");
        g_stop_requested = 1;
        break;
    case 2:
    {
        const char *ev = get_cstring(msg);
        printf(" -> OnPlayControlEvent \"%s\"\n", ev);
        if (strstr(ev, "PAUSE") || strstr(ev, "STOP")) g_play_event = 2;
        else if (strstr(ev, "PLAY") || strstr(ev, "RESUME")) g_play_event = 1;
        break;
    }
    case 3:
        printf(" -> OnVolumeChangeEvent \"%s\"\n", get_cstring(msg));
        break;
    case 5: {
        const char *a = get_cstring(msg);
        printf(" -> code5 \"%s\" \"%s\"\n", a, get_cstring(msg));
        break;
    }
    default:
        printf(" -> unknown\n");
    }
    fflush(stdout);
    return 0;
}

static void *lookup(struct binder_state *bs, const char *name)
{
    unsigned iodata[512 / 4];
    struct binder_io msg, reply;
    void *ptr;
    bio_init(&msg, iodata, sizeof(iodata), 4);
    bio_put_uint32(&msg, 0);
    bio_put_string16_x(&msg, SVC_MGR_NAME);
    bio_put_string16_x(&msg, name);
    if (binder_call(bs, &msg, &reply, BINDER_SERVICE_MANAGER, SVC_MGR_CHECK_SERVICE))
        return 0;
    ptr = bio_get_ref(&reply);
    if (ptr) binder_acquire(bs, ptr);
    binder_done(bs, &msg, &reply);
    return ptr;
}

/* code 1 PlayMySource(listener, source) / 2 DisconnectMySource(listener) / 3 NotifyPlaybackStopped() */
static int ss_call(struct binder_state *bs, void *svc, uint32_t code, int with_listener,
                   int with_int, uint32_t value, uint32_t *result)
{
    unsigned iodata[512 / 4];
    struct binder_io msg, reply;
    bio_init(&msg, iodata, sizeof(iodata), 4);
    /* BnSourceSwitch::onTransact reads arguments directly, without an interface token */
    if (with_listener) bio_put_obj(&msg, &g_listener_token);
    if (with_int) bio_put_uint32(&msg, value);
    if (binder_call(bs, &msg, &reply, svc, code)) return -1;
    if (result) *result = (reply.data_avail >= 4) ? bio_get_uint32(&reply) : 0xffffffffu;
    binder_done(bs, &msg, &reply);
    return 0;
}


/* Play a quiet test tone on hw:0,0 with the format airplay_v2 uses (S32_LE, 48 kHz, 2 ch). */
static void play_tone(double seconds)
{
    struct pcm_config cfg;
    memset(&cfg, 0, sizeof cfg);
    cfg.channels = 2; cfg.rate = 48000; cfg.period_size = 1024; cfg.period_count = 4;
    cfg.format = PCM_FORMAT_S32_LE;
    struct pcm *pcm = pcm_open(0, 0, PCM_OUT, &cfg);
    if (!pcm || !pcm_is_ready(pcm)) {
        printf("%7.3f pcm_open hw:0,0 failed: %s\n", now(), pcm ? pcm_get_error(pcm) : "no memory");
        if (pcm) pcm_close(pcm);
        return;
    }
    printf("%7.3f pcm_open hw:0,0 ok, playing %.1f s of 440 Hz at -30 dBFS\n", now(), seconds);
    static int32_t buf[1024 * 2];
    const double amp = 2147483647.0 * pow(10.0, -30.0 / 20.0);
    unsigned long n = 0, total = (unsigned long)(seconds * 48000);
    while (n < total) {
        for (int i = 0; i < 1024; i++, n++) {
            double fade = n < 2400 ? n / 2400.0 : (total - n < 2400 ? (total - n) / 2400.0 : 1.0);
            if (n >= total) fade = 0;
            int32_t v = (int32_t)(amp * fade * sin(2 * M_PI * 440.0 * n / 48000.0));
            buf[2 * i] = buf[2 * i + 1] = v;
        }
        if (pcm_write(pcm, buf, sizeof buf)) {
            printf("%7.3f pcm_write failed: %s\n", now(), pcm_get_error(pcm));
            break;
        }
    }
    pcm_close(pcm);
    printf("%7.3f tone done, pcm closed\n", now());
}

static void serve(struct binder_state *bs, double until)
{
    int fd = ((struct binder_state_pub *)bs)->fd;
    while (now() < until && !g_stop_requested) {
        struct pollfd p = { fd, POLLIN, 0 };
        if (poll(&p, 1, 250) <= 0) continue;
        uint32_t readbuf[64];
        struct binder_write_read bwr;
        memset(&bwr, 0, sizeof bwr);
        bwr.read_size = sizeof(readbuf);
        bwr.read_buffer = (unsigned)readbuf;
        if (ioctl(fd, BINDER_WRITE_READ, &bwr) < 0) {
            printf("%7.3f read failed: %s\n", now(), strerror(errno));
            return;
        }
        binder_parse(bs, 0, readbuf, bwr.read_consumed, listener);
    }
}

int main(int argc, char **argv)
{
    uint32_t source = argc > 1 ? (uint32_t)atoi(argv[1]) : 31;
    int hold = argc > 2 ? atoi(argv[2]) : 20;
    uint32_t r = 0, cmd;
    struct binder_state *bs;
    void *svc;

    setvbuf(stdout, 0, _IOLBF, 0);
    clock_gettime(CLOCK_MONOTONIC, &g_t0);
    bs = binder_open(128 * 1024);
    if (!bs) { printf("binder_open failed\n"); return 1; }
    g_nested_handler = listener;

    svc = lookup(bs, "libre.sourceswitch");
    printf("%7.3f libre.sourceswitch handle %p\n", now(), svc);
    if (!svc) return 2;

    cmd = BC_ENTER_LOOPER;
    binder_write(bs, &cmd, sizeof cmd);

    printf("%7.3f PlayMySource(listener, %u) ...\n", now(), source);
    if (ss_call(bs, svc, 1, 1, 1, source, &r)) { printf("PlayMySource failed\n"); return 3; }
    printf("%7.3f PlayMySource returned %d\n", now(), (int)r);
    if (argc > 3 && !strcmp(argv[3], "tone") && r == 1) {
        uint32_t u = 0;
        ss_call(bs, svc, 4, 1, 1, 0, &u);     /* UpdatePlayerState(listener, 0 = playing) */
        printf("%7.3f UpdatePlayerState(playing) returned %d\n", now(), (int)u);
        serve(bs, now() + 1.5);               /* give the controller time to unmute */
        play_tone(4.0);
        ss_call(bs, svc, 4, 1, 1, 1, &u);     /* UpdatePlayerState(listener, 1 = stopped) */
        printf("%7.3f UpdatePlayerState(stopped) returned %d\n", now(), (int)u);
    }

    if (argc > 3 && !strcmp(argv[3], "hold") && r == 1) {
        uint32_t u = 0;
        double end = now() + hold;
        ss_call(bs, svc, 4, 1, 1, 0, &u);     /* playing */
        printf("%7.3f holding the output as 'playing' for %d s\n", now(), hold);
        while (now() < end && !g_stop_requested) {
            serve(bs, now() + 0.5);
            if (g_play_event) {
                uint32_t st = (g_play_event == 2) ? 2 : 0;
                ss_call(bs, svc, 4, 1, 1, st, &u);
                printf("%7.3f mirrored play event: UpdatePlayerState(%u)\n", now(), st);
                g_play_event = 0;
            }
        }
    } else {
        serve(bs, now() + hold);
    }

    if (g_stop_requested) {
        ss_call(bs, svc, 3, 0, 0, 0, &r);
        printf("%7.3f told to stop: NotifyPlaybackStopped returned %d\n", now(), (int)r);
    } else {
        ss_call(bs, svc, 4, 1, 1, 1, &r);     /* stopped */
        ss_call(bs, svc, 2, 1, 0, 0, &r);
        printf("%7.3f DisconnectMySource returned %d\n", now(), (int)r);
    }
    serve(bs, now() + 1.0);    /* drain reference-count traffic */
    cmd = BC_EXIT_LOOPER;
    binder_write(bs, &cmd, sizeof cmd);
    printf("%7.3f done\n", now());
    return 0;
}
