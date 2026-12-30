/*
 * A stream that is easy to decode, for screens with a slow CPU.
 *
 * VideoToolbox has no way to turn off the deblocking filter, which was 40% of the decoding on an iMac
 * G4: 1024x768 film at 3 Mbit/s took it 47 ms a picture, x264's without the filter 26 (SSIM 0.991 and
 * 0.989), scrolling text 22 and 17. No CABAC, B pictures, weighted prediction or 8x8 transform either,
 * and one reference: the client writes only what changed since the last picture.
 *
 * More search and only whole macroblocks: 9% less decoding at the same size, and a slightly better
 * picture, for 0.3 ms here. Without a floor the quantizer sinks to 0 on a page where little moves, and
 * all of it is sent again and again in a quality nobody sees: twice the decoding.
 *
 * A picture is 2 ms of work every 33, for which macOS does not clock the cores up: 11 ms on an M4 Pro,
 * and four times the CPU time. So the encoder has a thread of its own, which announces each picture as
 * a work interval with a deadline, and x264's threads are part of it: 1.5 ms.
 */
#include "CX264.h"
#include <stdlib.h>

#ifdef HAVE_X264
#include <AudioToolbox/AudioWorkInterval.h>
#include <dispatch/dispatch.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <os/workgroup.h>
#include <pthread.h>
#include <sys/sysctl.h>
#include <x264.h>

struct mrs_x264 {
	x264_t *x;
	x264_param_t p;
	int64_t n;
	int full;	/* the bitrate it was opened with */
	os_workgroup_interval_t group;	/* NULL: does without */
	pthread_t thread;
	dispatch_semaphore_t go, done;
	/* For the thread: the picture, NULL to end; and what came of it. */
	x264_picture_t *in;
	x264_nal_t *nal;
	int size;
	bool is_key;
};

/* The group for the threads of the encoder that is being opened. */
void *mrs_x264_group;
static pthread_mutex_t opening = PTHREAD_MUTEX_INITIALIZER;

static uint64_t
ticks(double ms)
{
	mach_timebase_info_data_t tb;

	mach_timebase_info(&tb);
	return ms * 1e6 * tb.denom / tb.numer;
}

/* The calling thread is part of the group until it leaves. Such threads have to be real-time ones. */
void *
mrs_x264_join(void *group)
{
	struct thread_time_constraint_policy p = { ticks(33), ticks(3), ticks(6), 1 };
	os_workgroup_join_token_s *t;

	if (group == NULL || (t = calloc(1, sizeof *t)) == NULL)
		return NULL;
	thread_policy_set(pthread_mach_thread_np(pthread_self()), THREAD_TIME_CONSTRAINT_POLICY, (thread_policy_t)&p,
	    THREAD_TIME_CONSTRAINT_POLICY_COUNT);
	if (os_workgroup_join(group, t) != 0) {
		free(t);
		return NULL;
	}
	return t;
}

void
mrs_x264_leave(void *group, void *token)
{
	if (token != NULL)
		os_workgroup_leave(group, token);
	free(token);
}

static void *
run(void *v)
{
	mrs_x264 *e = v;
	void *token = mrs_x264_join(e->group);

	pthread_setname_np("mrs.x264");
	pthread_mutex_lock(&opening);
	mrs_x264_group = e->group;
	e->x = x264_encoder_open(&e->p);
	mrs_x264_group = NULL;
	pthread_mutex_unlock(&opening);
	dispatch_semaphore_signal(e->done);
	while (e->x != NULL) {
		x264_picture_t out;
		uint64_t now;
		int count;

		dispatch_semaphore_wait(e->go, DISPATCH_TIME_FOREVER);
		if (e->in == NULL)
			break;
		now = mach_absolute_time();
		if (token != NULL)
			os_workgroup_interval_start(e->group, now, now + ticks(4), NULL);
		e->size = x264_encoder_encode(e->x, &e->nal, &count, e->in, &out);
		e->is_key = out.b_keyframe;
		if (token != NULL)
			os_workgroup_interval_finish(e->group, NULL);
		dispatch_semaphore_signal(e->done);
	}
	if (e->x != NULL)
		x264_encoder_close(e->x);
	mrs_x264_leave(e->group, token);
	return NULL;
}

/*
 * A slice for each fast core, up to 8, but none smaller than 900 macroblocks: every edge between two costs the screen
 * time and the picture quality, and a small one is encoded in 3 ms by two.
 */
static int
slices(int w, int h)
{
	int n = 0;
	size_t len = sizeof n;

	if (sysctlbyname("hw.perflevel0.physicalcpu", &n, &len, NULL, 0) != 0)
		sysctlbyname("hw.physicalcpu", &n, &len, NULL, 0);
	n = n > 8 ? 8 : n;
	if (n > w * h / 256 / 900)
		n = w * h / 256 / 900;
	return n < 2 ? 2 : n;
}

static void
release(mrs_x264 *e)
{
	if (e->group != NULL)
		os_release(e->group);
	dispatch_release(e->go);
	dispatch_release(e->done);
	free(e);
}

/*
 * The quality is fixed, the bitrate only a limit: a still screen is sharp at once. A bitrate below the one it was opened with
 * means the screen cannot keep up (StreamPace): then up to 3 steps coarser, 7% more pictures on an iMac G3.
 */
static void
limit(x264_param_t *p, int bitrate, int full)
{
	double less = 1 - (double)bitrate / full;

	p->rc.f_rf_constant = 20 + (less > .45 ? 3 : less / .15);
	p->rc.i_vbv_max_bitrate = bitrate / 1000;
	p->rc.i_vbv_buffer_size = bitrate / 1000 / 4; /* a quarter of a second */
}

mrs_x264 *
mrs_x264_open(int width, int height, int fps, int bitrate)
{
	mrs_x264 *e = calloc(1, sizeof *e);
	x264_param_t *p = &e->p;

	x264_param_default_preset(p, "veryfast", "zerolatency");
	p->i_log_level = X264_LOG_ERROR;
	p->i_width = width;
	p->i_height = height;
	p->i_csp = X264_CSP_NV12;
	p->i_fps_num = fps;
	p->i_fps_den = 1;
	p->b_vfr_input = 0;
	p->i_threads = slices(width, height); /* of one picture, so none waits for the next */
	p->b_sliced_threads = 1;
	p->i_keyint_max = X264_KEYINT_MAX_INFINITE;
	p->i_scenecut_threshold = 0;
	p->i_frame_reference = 1;
	p->b_deblocking_filter = 0;
	p->b_cabac = 0;
	p->analyse.i_weighted_pred = X264_WEIGHTP_NONE;
	p->analyse.b_transform_8x8 = 0;
	p->analyse.i_subpel_refine = 6;
	p->analyse.b_psy = 0;
	p->analyse.inter = X264_ANALYSE_I4x4;
	p->rc.i_qp_min = 14;
	p->vui.i_colmatrix = 6; /* BT.601 */
	p->b_repeat_headers = 1;
	p->b_annexb = 1;
	p->rc.i_rc_method = X264_RC_CRF;
	e->full = bitrate;
	limit(p, bitrate, e->full);
	e->group = AudioWorkIntervalCreate("mrs.x264", OS_CLOCK_MACH_ABSOLUTE_TIME, NULL);
	e->go = dispatch_semaphore_create(0);
	e->done = dispatch_semaphore_create(0);
	if (pthread_create(&e->thread, NULL, run, e) != 0) {
		release(e);
		return NULL;
	}
	dispatch_semaphore_wait(e->done, DISPATCH_TIME_FOREVER);
	if (e->x == NULL) {
		pthread_join(e->thread, NULL);
		release(e);
		return NULL;
	}
	x264_encoder_parameters(e->x, p);
	return e;
}

void
mrs_x264_bitrate(mrs_x264 *e, int bitrate)
{
	limit(&e->p, bitrate, e->full);
	x264_encoder_reconfig(e->x, &e->p);
}

int
mrs_x264_encode(mrs_x264 *e, const uint8_t *y, int y_stride, const uint8_t *uv, int uv_stride, bool key,
    const uint8_t **out, bool *is_key)
{
	x264_picture_t in;

	x264_picture_init(&in);
	in.i_pts = e->n++;
	in.i_type = key ? X264_TYPE_IDR : X264_TYPE_AUTO;
	in.img.i_csp = X264_CSP_NV12;
	in.img.i_plane = 2;
	in.img.plane[0] = (uint8_t *)y;
	in.img.plane[1] = (uint8_t *)uv;
	in.img.i_stride[0] = y_stride;
	in.img.i_stride[1] = uv_stride;
	e->in = &in;
	dispatch_semaphore_signal(e->go);
	dispatch_semaphore_wait(e->done, DISPATCH_TIME_FOREVER);
	if (e->size <= 0)
		return -1;
	*out = e->nal[0].p_payload; /* the units follow each other in memory */
	*is_key = e->is_key;
	return e->size;
}

void
mrs_x264_close(mrs_x264 *e)
{
	e->in = NULL;
	dispatch_semaphore_signal(e->go);
	pthread_join(e->thread, NULL);
	release(e);
}
#else
mrs_x264 *mrs_x264_open(int width, int height, int fps, int bitrate) { return NULL; }
void mrs_x264_bitrate(mrs_x264 *e, int bitrate) { }
int mrs_x264_encode(mrs_x264 *e, const uint8_t *y, int y_stride, const uint8_t *uv, int uv_stride, bool key,
    const uint8_t **out, bool *is_key) { return -1; }
void mrs_x264_close(mrs_x264 *e) { }
#endif
