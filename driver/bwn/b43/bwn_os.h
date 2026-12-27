/*	$NetBSD$	*/
/*
 * bwn_os.h - NetBSD kernel primitives for the b43 side, which cannot call
 * them itself: the Linux shim defines mutex_init() and friends. NetBSD
 * types stay behind opaque pointers.
 */
#ifndef _DEV_PCI_BWN_OS_H_
#define _DEV_PCI_BWN_OS_H_

struct bwn_spin;

/* A spin mutex at IPL_NET (excludes the interrupt on every CPU). */
struct bwn_spin	*bwn_spin_alloc(void);
void	bwn_spin_enter(struct bwn_spin *);
void	bwn_spin_exit(struct bwn_spin *);

/* A SOFTINT_NET handler that runs with the kernel lock (not MPSAFE). */
void	*bwn_softint_establish(void (*)(void *), void *);
void	bwn_softint_schedule(void *);

#endif /* !_DEV_PCI_BWN_OS_H_ */
