/* H.264 by libavcodec, whose loops are written for AltiVec: 1.5-1.7 times openh264 on a 7450. */
#include <sys/param.h>
#ifdef __powerpc__
#include <sys/sysctl.h>
#endif
#include <stdlib.h>
#include <string.h>
#include "libavcodec/h264dec.h"
#include "libavcodec/mpegutils.h"
#include "ppc.h"

struct dec {
	AVCodecContext *c;
	AVPacket *p;
	uint8_t *buf;
	int size;
	const uint8_t *last;	/* luma of the picture before */
	int filtered;		/* the deblocking filter ran in this one */
	struct { const uint8_t *y; uint32_t seq; } held[8];	/* which picture is still in which frame buffer */
	int next, w, h;
	const uint8_t *cur;	/* the buffer in use, and the picture it held */
	uint32_t old;
	const struct mrs_beam *beam;
	uint8_t *mb;		/* the caller's: 1 for what changed, */
	int cap, seen;		/* its size, and for how many it is filled in */
	int still;		/* same() for the macroblock at hand, -1: not asked yet */
};

/* image/netbsd/ffmpeg-h264.patch */
extern void (*ff_mrs_mb)(const H264Context *, const H264SliceContext *, const uint8_t *, const uint8_t *, const uint8_t *);
extern int (*ff_mrs_keep)(const H264Context *, const H264SliceContext *);
extern int (*ff_mrs_run)(const H264Context *, const H264SliceContext *, int);
extern int ff_mrs_still;	/* the macroblock at hand is skipped in place */

#ifdef __powerpc__
/* What clang calls for 64-bit atomics, which a 32-bit PowerPC lacks. One core. */
uint64_t __atomic_load_8(const volatile void *p, int m) { return *(const volatile uint64_t *)p; }
void __atomic_store_8(volatile void *p, uint64_t v, int m) { *(volatile uint64_t *)p = v; }
/* Referenced by the SEI parser, built only with the AV1 parts. */
void ff_aom_uninit_film_grain_params(AVFilmGrainAFGS1Params *p) { }

extern int ff_mrs_claim;

int mrs_has_altivec(void)
{
	int v = 0, line = 0;
	size_t n = sizeof(v), m = sizeof(line);

	ff_mrs_claim = sysctlbyname("machdep.cachelinesize", &line, &m, NULL, 0) == 0 && line == 32;
	return sysctlbyname("machdep.altivec", &v, &n, NULL, 0) == 0 && v != 0;
}
#endif

void *mrs_av_open(void)
{
	const AVCodec *codec = avcodec_find_decoder(AV_CODEC_ID_H264);
	struct dec *d = calloc(1, sizeof(*d));

	if (codec == NULL || d == NULL || (d->c = avcodec_alloc_context3(codec)) == NULL)
		return NULL;
	d->c->thread_count = 1;
	d->c->flags |= AV_CODEC_FLAG_LOW_DELAY;
	d->p = av_packet_alloc();
	av_log_set_level(AV_LOG_QUIET);
	return avcodec_open2(d->c, codec, NULL) < 0 ? NULL : d;
}

void mrs_av_close(void *v)
{
	struct dec *d = v;

	avcodec_free_context(&d->c);
	av_packet_free(&d->p);
	free(d->buf);
	free(d);
}

void mrs_av_unref(void *ref)
{
	AVFrame *f = ref;

	av_frame_free(&f);
}

static struct dec *now;	/* the one that is decoding */

/* The encoder skipped it in place. */
static int skipped(const H264Context *h, int x, int y)
{
	const int16_t *mv = h->cur_pic.motion_val[0][4 * x + 4 * y * h->b_stride];

	return IS_SKIP(h->cur_pic.mb_type[x + y * h->mb_stride]) && mv[0] == 0 && mv[1] == 0;
}

/* What is skipped is as in the picture before. */
static int follows(const H264SliceContext *sl)
{
	return now->last != NULL && sl->ref_count[0] != 0 && sl->ref_list[0][0].data[0] == now->last;
}

static int same(const H264SliceContext *sl)
{
	return ff_mrs_still && follows(sl);
}

/* A macroblock that is as it was when the frame buffer held an earlier picture is there already: 1. */
static int keep(const H264Context *h, const H264SliceContext *sl)
{
	const struct mrs_beam *b = now->beam;
	const uint8_t *y = h->cur_pic.f->data[0];
	const uint32_t *at;
	int r;

	if (now->cur != y) {
		now->cur = y;
		now->old = 0;
		for (int i = 0; i < 8; i++)
			if (now->held[i].y == y)
				now->old = now->held[i].seq;
	}
	now->still = same(sl);
	if (now->old == 0 || sl->deblocking_filter || h->mb_width * h->mb_height != b->n)
		return 0;
	at = b->at + sl->mb_y * h->mb_width + sl->mb_x;
	if (*at <= now->old && now->still)
		return 1;
	/* Its neighbours: what did not change in the last picture may not in this one. */
	r = (sl->mb_x & 1) == 0 && sl->mb_x + 1 < h->mb_width && at[1] <= now->old ? 2 : 0;
	if ((sl->mb_x & 3) == 0 && sl->mb_x + 3 < h->mb_width && (at[1] <= now->old || at[2] <= now->old || at[3] <= now->old))
		r |= 4;
	return r;
}

/* Of the n macroblocks after this one, skipped in place: how many need no work at all, up to the first that does. */
static int run(const H264Context *h, const H264SliceContext *sl, int n)
{
	const struct mrs_beam *b = now->beam;
	int i = sl->mb_y * h->mb_width + sl->mb_x + 1, k;
	uint32_t seq = now->old;

	if (seq == 0 || now->cur != h->cur_pic.f->data[0] || sl->deblocking_filter || h->mb_width * h->mb_height != b->n ||
	    i + n > now->cap || !follows(sl))
		return 0;
	if (b->dst != NULL && b->have < seq)
		seq = b->have;
	for (k = 0; k < n && b->at[i + k] <= seq; k++)
		now->mb[i + k] = 0;
	now->seen += k;
	return k;
}

/* This frame buffer holds the picture `seq` from now on. */
static void hold(struct dec *d, const uint8_t *y, uint32_t seq)
{
	int i;

	for (i = 0; i < 8 && d->held[i].y != y; i++)
		;
	if (i == 8)
		i = d->next++ % 8;
	d->held[i].y = y;
	d->held[i].seq = seq;
}

/* A macroblock is done. Written while the next ones are worked on, it costs half as much as after the picture. */
static void done(const H264Context *h, const H264SliceContext *sl, const uint8_t *y, const uint8_t *cb, const uint8_t *cr)
{
	const struct mrs_beam *b = now->beam;
	int w = h->mb_width, i = sl->mb_y * w + sl->mb_x, still = now->still < 0 ? same(sl) : now->still;

	now->still = -1;
	if (i < now->cap) {
		now->mb[i] = !still;
		now->seen++;
	}
	if (sl->deblocking_filter)
		now->filtered = 1; /* not done yet */
	else if (b->dst != NULL && w * h->mb_height == b->n && (b->at[i] > b->have || !still)) {
		mrs_vmx_mb(b->dst + sl->mb_y * 16 * w * 32 + sl->mb_x * 32, w * 32, y, cb, cr, sl->linesize, sl->uvlinesize);
		b->written[i] = 1;
	}
}

/*
 * Which macroblocks differ from the picture before: all but those the encoder skipped in place, and
 * the neighbours of the others if the deblocking filter touched their edges.
 */
static void changes(struct dec *d, const AVFrame *f, uint8_t *mb, int cap)
{
	const H264Context *h = d->c->priv_data;
	const H264SliceContext *sl = &h->slice_ctx[0];
	int w = h->mb_width, n = w * h->mb_height, e = d->filtered, x, y, i, j;

	if (n > cap)
		return;
	if (d->last == NULL || h->cur_pic.mb_type == NULL || h->cur_pic.motion_val[0] == NULL || sl->ref_count[0] == 0 ||
	    h->cur_pic.f == NULL || h->cur_pic.f->data[0] != f->data[0] ||
	    sl->ref_list[0][0].data[0] != d->last || f->decode_error_flags != 0) {
		memset(mb, 1, n);
		return;
	}
	if (e == 0 && d->seen == n)
		return; /* done() saw them all */
	memset(mb, 0, n);
	for (y = 0; y < h->mb_height; y++)
		for (x = 0; x < w; x++) {
			if (skipped(h, x, y))
				continue;
			for (j = MAX(y - e, 0); j <= MIN(y + e, h->mb_height - 1); j++)
				for (i = MAX(x - e, 0); i <= MIN(x + e, w - 1); i++)
					mb[j * w + i] = 1;
		}
}

static int decode(struct dec *d, const uint8_t *nal, int len, struct mrs_pic *out, uint8_t *mb, int cap, const struct mrs_beam *beam)
{
	const H264Context *h;
	AVFrame *f;
	int r;

	if (len + AV_INPUT_BUFFER_PADDING_SIZE > d->size) {
		free(d->buf);
		d->size = len + AV_INPUT_BUFFER_PADDING_SIZE + 65536;
		if ((d->buf = malloc(d->size)) == NULL)
			return d->size = 0, -1;
	}
	memcpy(d->buf, nal, len);
	memset(d->buf + len, 0, AV_INPUT_BUFFER_PADDING_SIZE);
	d->p->data = d->buf;
	d->p->size = len;
	now = d;
	d->beam = beam;
	d->mb = mb;
	d->cap = cap;
	d->seen = 0;
	d->still = -1;
	d->filtered = 0;
	d->cur = NULL;
	ff_mrs_mb = done;
	ff_mrs_keep = keep;
	ff_mrs_run = run;
	if ((r = avcodec_send_packet(d->c, d->p)) < 0)
		return d->last = NULL, r;
	if ((f = av_frame_alloc()) == NULL)
		return -1;
	if ((r = avcodec_receive_frame(d->c, f)) < 0) {
		av_frame_free(&f);
		return r == AVERROR(EAGAIN) ? 0 : (d->last = NULL, r);
	}
	if (f->format != AV_PIX_FMT_YUV420P && f->format != AV_PIX_FMT_YUVJ420P) {
		av_frame_free(&f);
		return -2;
	}
	changes(d, f, mb, cap);
	d->last = f->data[0];
	*out = (struct mrs_pic){ f->data[0], f->data[1], f->data[2], f->linesize[0], f->linesize[1], f->width, f->height, f };
	h = d->c->priv_data;
	return h->cur_pic.f != NULL && h->cur_pic.f->data[0] == f->data[0] && f->decode_error_flags == 0 ? 2 : 1;
}

/*
 * 1: a picture. 2: it is the one just decoded, whole, and what `beam` says was written is it. 0: none yet.
 * Below 0: an error. mb: one byte a macroblock, set where it changed.
 */
int mrs_av_decode(void *v, const uint8_t *nal, int len, struct mrs_pic *out, uint8_t *mb, int cap, const struct mrs_beam *beam)
{
	struct dec *d = v;
	int r = decode(d, nal, len, out, mb, cap, beam);

	if (r != 2 || d->filtered || beam->n == 0 || out->w != d->w || out->h != d->h)
		memset(d->held, 0, sizeof(d->held));
	else
		hold(d, out->y, beam->seq);
	if (r > 0) {
		d->w = out->w;
		d->h = out->h;
	}
	return r;
}
