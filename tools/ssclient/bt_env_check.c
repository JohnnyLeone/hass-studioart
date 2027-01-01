/* SPDX-License-Identifier: MIT
 * LS9 p3957 only. One local Binder lookup and two fixed read operations.
 * No listener, network, settings writer, shell utility or reboot action.
 */
#include <stdint.h>
#include <stdio.h>
#include <string.h>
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

int main(int argc, char **argv)
{
    (void)argv;
    if (argc != 1)
        return 2;
    alarm(5);
    struct binder_state *bs = binder_open(128 * 1024);
    if (!bs)
        return 1;
    void *service = lookup(bs);
    int mode = -1;
    if (service) {
        mode = read_mode(bs, service, 1);
        if (mode >= 0 && read_mode(bs, service, 0) != mode)
            mode = -1;
        binder_release(bs, service);
    }
    binder_close(bs);
    alarm(0);
    if (mode < 0) {
        fputs("No matching p3957 Bluetooth settings reads.\n", stderr);
        return 1;
    }
    printf("LibreEnv BT_CONTROLLER=%d by name and ID\n", mode);
    return mode == 3 ? 0 : 10;
}
