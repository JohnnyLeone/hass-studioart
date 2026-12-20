/* SPDX-License-Identifier: MIT -- logging shim for AOSP binder.c */
#include <stdio.h>
#include <string.h>
#define LOGE(...) fprintf(stderr, __VA_ARGS__)
#define LOGI(...) fprintf(stderr, __VA_ARGS__)
