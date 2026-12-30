/* x264 as the slow screens need it: see x264enc.c. */
#pragma once
#include <stdbool.h>
#include <stdint.h>

typedef struct mrs_x264 mrs_x264;

/* NULL when built without x264 (server/x264.sh) or on a size it refuses. */
mrs_x264 *_Nullable mrs_x264_open(int width, int height, int fps, int bitrate);
/* Bits per second the stream stays under. */
void mrs_x264_bitrate(mrs_x264 *_Nonnull e, int bitrate);
/* NV12, video range, in; one access unit in Annex-B out, valid until the next call. Its size, or -1. */
int mrs_x264_encode(mrs_x264 *_Nonnull e, const uint8_t *_Nonnull y, int y_stride, const uint8_t *_Nonnull uv,
    int uv_stride, bool key, const uint8_t *_Nullable *_Nonnull out, bool *_Nonnull is_key);
void mrs_x264_close(mrs_x264 *_Nonnull e);

/*
 * Two pictures without a visible difference: in no block more than `mean` / 16 on average, or `most` in one place.
 * found_*: the largest, only set when true.
 */
bool mrs_same(const uint8_t *_Nonnull a, int a_stride, const uint8_t *_Nonnull b, int b_stride, int bytes, int rows,
    int mean, int most, int *_Nonnull found_mean, int *_Nonnull found_most);
