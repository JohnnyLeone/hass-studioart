/* SPDX-License-Identifier: MIT
 * LS9 p3957 only. Local Binder lookups and two fixed read operations.
 * No listener, network, settings writer, shell utility or reboot action.
 */
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "binder.h"

enum { GET_BY_NAME = 1, GET_BY_ID = 2, BT_CONTROLLER_ID = 0x44 };

static void *lookup(struct binder_state *bs)
{
    uint32_t buf[128] = {0};
    struct binder_io msg, reply;
    bio_init(&msg, buf, sizeof(buf), 0);
    bio_put_uint32(&msg, 0);
    bio_put_string16_x(&msg, SVC_MGR_NAME);
    bio_put_string16_x(&msg, "libre.EnvItems");
    if (binder_call(bs, &msg, &reply, BINDER_SERVICE_MANAGER, SVC_MGR_CHECK_SERVICE))
        return NULL;
    void *service = bio_get_ref(&reply);
    if (service)
        binder_acquire(bs, service);
    binder_done(bs, &msg, &reply);
    return service;
}

static int read_mode(struct binder_state *bs, void *service, int by_name)
{
    uint32_t buf[4] = {0};
    struct binder_io msg, reply;
    bio_init(&msg, buf, sizeof(buf), 0);
    if (by_name) {
        /* Parcel::writeCString, NUL terminated and padded to four bytes. */
        memcpy(buf, "BT_CONTROLLER", sizeof("BT_CONTROLLER"));
        msg.data += sizeof(buf);
        msg.data_avail = 0;
    } else {
        bio_put_uint32(&msg, BT_CONTROLLER_ID);
    }
    if (binder_call(bs, &msg, &reply, service, by_name ? GET_BY_NAME : GET_BY_ID))
        return -1;

    /* Successful getter replies contain int32 zero and a padded C string. */
    int result = -1;
    if (reply.offs_avail == 0 && reply.data_avail == 8 &&
        bio_get_uint32(&reply) == 0 && reply.data[1] == 0 &&
        (reply.data[0] == '0' || reply.data[0] == '3'))
        result = reply.data[0] - '0';
    binder_done(bs, &msg, &reply);
    return result;
}

enum { UNAVAILABLE = -2, INVALID = -1 };

static int sample(void)
{
    struct binder_state *bs = binder_open(128 * 1024);
    if (!bs)
        return UNAVAILABLE;
    void *service = lookup(bs);
    int mode = UNAVAILABLE;
    if (service) {
        mode = read_mode(bs, service, 1);
        if (mode >= 0 && read_mode(bs, service, 0) != mode)
            mode = INVALID;
        binder_release(bs, service);
    }
    binder_close(bs);
    return mode;
}

/* Only the supervisor's own child talks to Binder. Never signal a service. */
static int probe(void)
{
    alarm(3);  /* secondary bound if the supervising process exits */
    int mode = sample();
    for (int i = 0; mode == UNAVAILABLE && i < 10; ++i) {
        if (nanosleep(&(struct timespec){0, 100000000}, NULL))
            return 1;
        mode = sample();
    }
    if (mode < 0 || nanosleep(&(struct timespec){1, 0}, NULL) || sample() != mode)
        return 1;
    return mode == 3 ? 0 : 10;
}

static int64_t monotonic_ms(void)
{
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now))
        return -1;
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static int supervise(void)
{
    /* Replace the simulated two-second sleep in the foreground. p3957 ash
     * loses a completed background job's status across a foreground sleep. */
    enum { MIN_MS = 2000, DEADLINE_MS = 2500 };
    const int64_t start = monotonic_ms();
    if (start < 0 || signal(SIGCHLD, SIG_DFL) == SIG_ERR)
        return 1;
    pid_t pid = fork();
    if (pid < 0)
        return 1;
    if (pid == 0) {
        /* Only the supervisor reports to the shell. A stuck Binder reader
         * must not keep the command substitution's output pipe open. */
        close(STDOUT_FILENO);
        _exit(probe());
    }

    int status, result = 1, reaped = 0;
    int64_t now, probe_ms = -1;
    for (;;) {
        if (!reaped) {
            pid_t done = waitpid(pid, &status, WNOHANG);
            if (done < 0 && errno != EINTR)
                return 1;
            reaped = done == pid;
        }
        now = monotonic_ms();
        if (reaped && probe_ms < 0 && now >= start)
            probe_ms = now - start;
        if (now < start || now - start >= DEADLINE_MS) {
            if (!reaped) {
                kill(pid, SIGKILL);
                /* Never wait indefinitely for a stuck kernel call. */
                waitpid(pid, &status, WNOHANG);
            }
            if (now >= start)
                result = 124;
            break;
        }
        if (reaped && now - start >= MIN_MS) {
            if (WIFEXITED(status)) {
                int code = WEXITSTATUS(status);
                if (code == 0 || code == 10)
                    result = code;
            }
            break;
        }
        long ms = reaped ? MIN_MS - (now - start) : 10;
        nanosleep(&(struct timespec){ms / 1000, (ms % 1000) * 1000000}, NULL);
    }
    printf("rehearsal check=%s probe_ms=%lld elapsed_ms=%lld\n",
           result == 0 ? "stock" : result == 10 ? "disabled" :
           result == 124 ? "timeout" : "unknown",
           (long long)probe_ms, (long long)(now < start ? -1 : now - start));
    return result;
}

int main(int argc, char **argv)
{
    if (argc == 2 && !strcmp(argv[1], "--supervise"))
        return supervise();
    int boot = argc == 2 && !strcmp(argv[1], "--boot-check");
    if (argc != 1 && !boot)
        return 2;
    /* A single deadline covers all lookups, including a stalled Binder call.
     * Wait for publication only. A bad read or disappearing service is final. */
    alarm(boot ? 20 : 5);
    int mode = sample();
    if (boot) {
        for (int i = 1; mode == UNAVAILABLE && i < 15; ++i) {
            sleep(1);
            mode = sample();
        }
        if (mode >= 0) {
            sleep(1);
            if (sample() != mode)
                mode = INVALID;
        }
    }
    alarm(0);
    if (mode < 0) {
        fputs("No matching p3957 Bluetooth settings reads.\n", stderr);
        return 1;
    }
    printf("LibreEnv BT_CONTROLLER=%d by name and ID%s\n", mode,
           boot ? " twice (boot rehearsal only)" : "");
    return mode == 3 ? 0 : 10;
}
