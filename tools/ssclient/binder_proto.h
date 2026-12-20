/* SPDX-License-Identifier: MIT
 *
 * Minimal Binder driver protocol for a 32-bit ARM Linux 3.8 kernel
 * (Android 4.0 era, protocol version 7). Written for this tool; it only
 * declares what ssclient and AOSP's servicemanager binder.c use.
 * Values were checked against the kernel's own header at build time.
 */
#ifndef SSCLIENT_BINDER_PROTO_H
#define SSCLIENT_BINDER_PROTO_H

#include <stdint.h>
#include <sys/ioctl.h>
#include <sys/types.h>

/* Read/write exchange with the driver; 32-bit longs on ARM. */
struct binder_write_read {
    signed long write_size;
    signed long write_consumed;
    unsigned long write_buffer;
    signed long read_size;
    signed long read_consumed;
    unsigned long read_buffer;
};

/* Sizes only matter for the ioctl and command numbers below. */
struct ssclient_txn_data {          /* kernel: struct binder_transaction_data */
    uint32_t target, cookie, code, flags;
    int32_t sender_pid;
    uint32_t sender_euid, data_size, offsets_size, buffer, offsets;
};
struct ssclient_ptr_cookie { uint32_t ptr, cookie; };

#define BINDER_WRITE_READ      _IOWR('b', 1, struct binder_write_read)
#define BINDER_SET_CONTEXT_MGR _IOW('b', 7, int)

#define SSCLIENT_OBJ_TYPE(a, b, c) (((a) << 24) | ((b) << 16) | ((c) << 8) | 0x85)
#define BINDER_TYPE_BINDER SSCLIENT_OBJ_TYPE('s', 'b', '*')
#define BINDER_TYPE_HANDLE SSCLIENT_OBJ_TYPE('s', 'h', '*')
#define FLAT_BINDER_FLAG_ACCEPTS_FDS 0x100

#define TF_ONE_WAY     0x01
#define TF_STATUS_CODE 0x08

/* Commands from user space to the driver */
#define BC_TRANSACTION   _IOW('c', 0, struct ssclient_txn_data)
#define BC_REPLY         _IOW('c', 1, struct ssclient_txn_data)
#define BC_FREE_BUFFER   _IOW('c', 3, int)
#define BC_INCREFS       _IOW('c', 4, int)
#define BC_ACQUIRE       _IOW('c', 5, int)
#define BC_RELEASE       _IOW('c', 6, int)
#define BC_DECREFS       _IOW('c', 7, int)
#define BC_INCREFS_DONE  _IOW('c', 8, struct ssclient_ptr_cookie)
#define BC_ACQUIRE_DONE  _IOW('c', 9, struct ssclient_ptr_cookie)
#define BC_ENTER_LOOPER  _IO('c', 12)
#define BC_EXIT_LOOPER   _IO('c', 13)
#define BC_REQUEST_DEATH_NOTIFICATION _IOW('c', 14, struct ssclient_ptr_cookie)

/* Returns from the driver */
#define BR_ERROR                _IOR('r', 0, int)
#define BR_OK                   _IO('r', 1)
#define BR_TRANSACTION          _IOR('r', 2, struct ssclient_txn_data)
#define BR_REPLY                _IOR('r', 3, struct ssclient_txn_data)
#define BR_DEAD_REPLY           _IO('r', 5)
#define BR_TRANSACTION_COMPLETE _IO('r', 6)
#define BR_INCREFS              _IOR('r', 7, struct ssclient_ptr_cookie)
#define BR_ACQUIRE              _IOR('r', 8, struct ssclient_ptr_cookie)
#define BR_RELEASE              _IOR('r', 9, struct ssclient_ptr_cookie)
#define BR_DECREFS              _IOR('r', 10, struct ssclient_ptr_cookie)
#define BR_NOOP                 _IO('r', 12)
#define BR_SPAWN_LOOPER         _IO('r', 13)
#define BR_DEAD_BINDER          _IOR('r', 15, void *)
#define BR_FAILED_REPLY         _IO('r', 17)

#endif
