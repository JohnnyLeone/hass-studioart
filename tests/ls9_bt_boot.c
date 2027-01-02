/* Compile alone. Run the real CLI against a synthetic clock and Binder service.
 * No driver, files, service registration, network or firmware required. */
#define _POSIX_C_SOURCE 200809L
#include <assert.h>
#include <stdlib.h>
#define main check_main
#define sleep fake_sleep
#define alarm fake_alarm
#include "../tools/ssclient/bt_env_check.c"
#undef main

static unsigned elapsed, limit, reads;
static const char *script;
static int handle;

unsigned fake_alarm(unsigned seconds)
{
    assert(seconds == 0 || !limit);
    limit = seconds;
    return 0;
}

unsigned fake_sleep(unsigned seconds)
{
    elapsed += seconds;
    assert(elapsed < limit);
    return 0;
}

struct binder_state *binder_open(unsigned size)
{
    assert(size && limit && *script);
    if (*script == '!')
        raise(SIGTERM);
    if (*script == '~')
        for (;;)
            pause();  /* the parent must bound a hung read */
    if (*script == 'x')
        _exit(42);
    reads = 0;
    return (struct binder_state *)&handle;
}

void binder_close(struct binder_state *bs)
{
    assert(bs && !handle);
    ++script;
}

void binder_acquire(struct binder_state *bs, void *ptr)
{
    assert(bs && ptr == &handle && !handle);
    handle = 1;
}

void binder_release(struct binder_state *bs, void *ptr)
{
    assert(bs && ptr == &handle && handle == 1);
    handle = 0;
}

void binder_done(struct binder_state *bs, struct binder_io *msg, struct binder_io *reply)
{
    assert(bs && msg && reply);
}

void bio_init(struct binder_io *msg, void *data, uint32_t size, uint32_t offsets)
{
    assert(size >= 16 && !offsets);
    msg->data = msg->data0 = data;
    msg->data_avail = size;
}

void bio_put_uint32(struct binder_io *msg, uint32_t value)
{
    memcpy(msg->data, &value, 4);
    msg->data += 4;
}

void bio_put_string16_x(struct binder_io *msg, const char *name)
{
    assert(msg && (!strcmp(name, SVC_MGR_NAME) || !strcmp(name, "libre.EnvItems")));
}

uint32_t bio_get_uint32(struct binder_io *msg)
{
    uint32_t value;
    memcpy(&value, msg->data, 4);
    msg->data += 4;
    return value;
}

void *bio_get_ref(struct binder_io *msg)
{
    assert(msg);
    return *script == '-' ? NULL : &handle;
}

int binder_call(struct binder_state *bs, struct binder_io *msg, struct binder_io *reply,
                void *target, uint32_t code)
{
    static char data[8];
    assert(bs);
    if (!target) {
        assert(code == SVC_MGR_CHECK_SERVICE);
        return 0;
    }
    assert(handle && target == &handle && code == ++reads);
    if (code == 1)
        assert(msg->data - msg->data0 == 16 &&
               !memcmp(msg->data0, "BT_CONTROLLER\0\0", 16));
    else
        assert(code == 2 && msg->data - msg->data0 == 4 &&
               !memcmp(msg->data0, "\104\0\0\0", 4));
    if (*script == '@') {
        /* Offline replay only. Ask the parent for a fresh emulated getter. */
        fprintf(stderr, "read %u\n", code);
        fflush(stderr);
        int value = getchar();
        if (value == EOF)
            return -1;
        data[4] = (char)value;
    } else {
        data[4] = *script == '?' ? (code == 1 ? '3' : '0') : *script;
    }
    reply->data = data;
    reply->offs_avail = 0;
    reply->data_avail = sizeof(data);
    return 0;
}

static void run(const char *samples, int expected)
{
    char *args[] = {"check", "--boot-check", NULL};
    script = samples;
    elapsed = 0;
    assert(check_main(2, args) == expected);
    assert(!*script && !limit && elapsed + 1 == strlen(samples));
}

int main(int argc, char **argv)
{
    if (argc == 2 && !strcmp(argv[1], "--supervise")) {
        script = getenv("SIMULATED_READS");
        assert(script);
        return check_main(argc, argv);
    }
    run("33", 0);
    run("---00", 10);
    run("--------------33", 0);
    run("---------------", 1);
    run("3-", 1);
    run("30", 1);
    run("03", 1);
    run("?", 1);
    run("1", 1);
    puts("Nine read-only boot scenarios passed.");
    return 0;
}
