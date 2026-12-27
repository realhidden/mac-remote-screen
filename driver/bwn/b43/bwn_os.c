/*	$NetBSD$	*/
/*
 * bwn_os.c - see bwn_os.h. Plain NetBSD headers only, no Linux shim.
 */
#include <sys/param.h>
#include <sys/types.h>
#include <sys/kmem.h>
#include <sys/mutex.h>
#include <sys/intr.h>

#include "bwn_os.h"

struct bwn_spin {
	kmutex_t	mtx;
};

struct bwn_spin *
bwn_spin_alloc(void)
{
	struct bwn_spin *s = kmem_zalloc(sizeof(*s), KM_SLEEP);

	mutex_init(&s->mtx, MUTEX_DEFAULT, IPL_NET);
	return s;
}

void
bwn_spin_enter(struct bwn_spin *s)
{
	mutex_spin_enter(&s->mtx);
}

void
bwn_spin_exit(struct bwn_spin *s)
{
	mutex_spin_exit(&s->mtx);
}

void *
bwn_softint_establish(void (*fn)(void *), void *arg)
{
	return softint_establish(SOFTINT_NET, fn, arg);
}

void
bwn_softint_schedule(void *si)
{
	softint_schedule(si);
}
