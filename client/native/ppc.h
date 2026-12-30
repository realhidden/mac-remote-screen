/* PowerPC Macs: H.264 by libavcodec, pixels by AltiVec, the video overlays of the GeForce2 MX and the Rage Pro. */
#include <stddef.h>
#include <stdint.h>
struct mrs_pic {
	const uint8_t *y, *cb, *cr;
	int32_t sy, sc, w, h;
	void *ref;		/* an AVFrame that keeps the planes alive: mrs_av_unref */
};
/* A picture that is written to video memory while it is decoded. */
struct mrs_beam {
	uint8_t *dst;		/* NULL: not this one */
	const uint32_t *at;	/* for each macroblock, the picture that changed it last */
	uint32_t seq;		/* the number of the one to decode */
	uint8_t *written;
	uint32_t have;		/* the picture dst holds */
	int32_t n;		/* macroblocks */
};
int mrs_has_altivec(void);
void *mrs_av_open(void);
void mrs_av_close(void *);
#define MRS_ROOM (256 * 1024)	/* what a damaged stream may make libavcodec read past its end */
/* The stream's length, and what can be read after it: MRS_ROOM, or it is copied. */
int mrs_av_decode(void *, const uint8_t *, int, int, struct mrs_pic *, uint8_t *, int, const struct mrs_beam *);
void mrs_av_unref(void *);
void mrs_vmx_uyvy(const struct mrs_pic *, uint8_t *, int, int, int, int);
void mrs_vmx_mb(uint8_t *, int, const uint8_t *, const uint8_t *, const uint8_t *, int, int);
void mrs_vmx_copy(uint8_t *, const uint8_t *, int);
int mrs_vmx_equal(const uint8_t *, const uint8_t *, int);
void mrs_g3_copy(uint8_t *, const uint8_t *, int);
void mrs_g3_rgb(const struct mrs_pic *, uint8_t *, int, int, int, int);
#define MRS_RAGE_MBS 48	/* the Rage Pro's overlay is 768 pixels wide at most */
#define MRS_RAGE_PITCH(w) ((w) < MRS_RAGE_MBS * 16 ? (w) : MRS_RAGE_MBS * 16)
extern int mrs_g3_burst;
extern uint8_t *mrs_g3_fb, *mrs_g3_fb_end;
void mrs_g3_mb(uint8_t *, int, int, int, int, const uint8_t *, const uint8_t *, const uint8_t *, int, int);
void mrs_g3_four(uint8_t *, int, int, int, int, int, const uint8_t *, const uint8_t *, const uint8_t *, int, int);
void mrs_g3_planes(const struct mrs_pic *, uint8_t *, int, int, int);
/* Cache lines the decoder will need, up to a NULL; mrs_g3_ahead() fetches the next one (ffmpeg-h264.patch, ff_mrs_ahead). */
extern const uint8_t **mrs_g3_line, *mrs_g3_lines[13];
static inline __attribute__((always_inline)) void mrs_g3_ahead(void)
{
	const uint8_t **l = mrs_g3_line, *p = *l;

	if (p != NULL) {
		mrs_g3_line = l + 1;
		__asm volatile("dcbt 0,%0" :: "r"(p));
	}
}
void mrs_g3_block(uint8_t *, const uint8_t *, ptrdiff_t, int, int);
typedef void (*mrs_qpel)(uint8_t *, const uint8_t *, ptrdiff_t);
void mrs_g3_chroma8(uint8_t *, const uint8_t *, ptrdiff_t, int, int, int);
void mrs_g3_qpel(mrs_qpel *, mrs_qpel *);	/* 16 * 16 and 8 * 8 */
void mrs_g3_idct(uint8_t *, int16_t *, ptrdiff_t);
void mrs_g3_idct_dc(uint8_t *, int16_t *, ptrdiff_t);
void mrs_g3_idct16(uint8_t *, const int *, int16_t *, int, const uint8_t *);
void mrs_g3_idct16intra(uint8_t *, const int *, int16_t *, int, const uint8_t *);
void mrs_g3_idct8(uint8_t **, const int *, int16_t *, int, const uint8_t *);
int mrs_rage_open(int, int, int);
void mrs_rage_hide(void);
void mrs_rage_close(void);
void mrs_rage_show(int, int, int, int);
extern uint8_t *mrs_rage_overlay[3];
extern int mrs_rage_fetches;	/* the card fetches pictures from RAM itself: from memory of */
void *mrs_rage_alloc(size_t);	/* this one, NULL if it cannot */
void mrs_rage_free(void *, uint8_t *);
int mrs_rage_fetch(int, const struct mrs_pic *, const uint8_t *, int);
uint8_t *mrs_nv_open(int, int, int, int);
void mrs_nv_off(void);
int mrs_nv_busy(int);
void mrs_nv_show(int, int, int, int);
void mrs_nv_hide(void);
extern uint8_t *mrs_nv_overlay[3];
