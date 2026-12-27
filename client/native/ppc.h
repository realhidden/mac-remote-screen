/* PowerPC Macs with AltiVec: H.264 by libavcodec, pixels by AltiVec, the GeForce2 MX's true colour and video overlay. */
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
int mrs_av_decode(void *, const uint8_t *, int, struct mrs_pic *, uint8_t *, int, const struct mrs_beam *);
void mrs_av_unref(void *);
void mrs_vmx_uyvy(const struct mrs_pic *, uint8_t *, int, int, int, int);
void mrs_vmx_mb(uint8_t *, int, const uint8_t *, const uint8_t *, const uint8_t *, int, int);
void mrs_vmx_copy(uint8_t *, const uint8_t *, int);
int mrs_vmx_equal(const uint8_t *, const uint8_t *, int);
uint8_t *mrs_nv_open(int, int, int, int);
void mrs_nv_off(void);
int mrs_nv_busy(int);
void mrs_nv_show(int, int, int, int);
void mrs_nv_hide(void);
extern uint8_t *mrs_nv_overlay[3];
