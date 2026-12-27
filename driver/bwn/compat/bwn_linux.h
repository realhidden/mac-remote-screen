/* SPDX-License-Identifier: GPL-2.0 */
/*
 * bwn_linux.h - the slice of the Linux kernel API the b43 port uses, on
 * NetBSD. Every <linux/...> header under compat/ includes only this, so the
 * b43 sources compile with their include lines unchanged.
 *
 * Deliberately minimal: add what a compile error asks for, nothing more.
 * All NetBSD headers are included first, because some Linux names (min, max)
 * are functions in libkern and become macros here.
 */
#ifndef BWN_LINUX_H
#define BWN_LINUX_H

#include <sys/param.h>
#include <sys/types.h>
#include <sys/systm.h>
#include <sys/errno.h>
#include <sys/malloc.h>
#include <sys/atomic.h>
#include <sys/endian.h>
#include <sys/kernel.h>
#include <sys/bus.h>
#include <sys/bitops.h>

/*
 * NetBSD's malloc(9)/free(9) are two- and three-argument macros, which break
 * b43's function-pointer members named free (phy->ops->free(dev)).
 */
#undef malloc
#undef free

/* --- types --- */
typedef uint8_t		u8;
typedef uint16_t	u16;
typedef uint32_t	u32;
typedef uint64_t	u64;
typedef int8_t		s8;
typedef int16_t		s16;
typedef int32_t		s32;
typedef int64_t		s64;
typedef uint8_t		__u8;
typedef uint16_t	__u16;
typedef uint32_t	__u32;
typedef uint64_t	__u64;
typedef int8_t		__s8;
typedef int16_t		__s16;
typedef int32_t		__s32;
typedef uint16_t	__le16;
typedef uint32_t	__le32;
typedef uint64_t	__le64;
typedef uint16_t	__be16;
typedef uint32_t	__be32;
typedef uint64_t	__be64;
typedef uint64_t	dma_addr_t;
typedef int		gfp_t;

/* --- compiler --- */
#define __iomem
#define __must_check
#define __force
#define __init
#define __exit
#define __cold
#ifndef __printf
#define __printf(a, b)	__printflike(a, b)
#endif
#ifndef __always_inline
#define __always_inline	inline __attribute__((__always_inline__))
#endif
#ifndef fallthrough
#define fallthrough	__attribute__((__fallthrough__))
#endif
#define likely(x)	__predict_true(x)
#define unlikely(x)	__predict_false(x)
#define EXPORT_SYMBOL(x)
#define EXPORT_SYMBOL_GPL(x)
#define BUILD_BUG_ON(c)	((void)sizeof(char[1 - 2 * !!(c)]))
#define READ_ONCE(x)	(*(const volatile __typeof__(x) *)&(x))
#define WRITE_ONCE(x, v) (*(volatile __typeof__(x) *)&(x) = (v))

/* --- arithmetic --- */
#define BIT(n)		(1UL << (n))
#define fls(x)		fls32(x)
#define hweight32(x)	popcount32(x)
#define hweight16(x)	popcount32((u16)(x))
#define hweight8(x)	popcount32((u8)(x))
#define swab16(x)	bswap16(x)
#define swab32(x)	bswap32(x)
#define get_unaligned_be16(p)	be16dec(p)
#define get_unaligned_be32(p)	be32dec(p)
#define get_unaligned_le16(p)	le16dec(p)
#define get_unaligned_le32(p)	le32dec(p)
#define __maybe_unused	__unused
#define dump_stack()	do { } while (0)
#define net_ratelimit()	1
#define PCI_VENDOR_ID_BROADCOM	0x14e4
#define PCI_VENDOR_ID_APPLE	0x106b
#define GENMASK(h, l)	(((~0UL) << (l)) & (~0UL >> (sizeof(long) * 8 - 1 - (h))))
#define ARRAY_SIZE(a)	__arraycount(a)
#undef min
#undef max
#define min(x, y)	({ __typeof__(x) _x = (x); __typeof__(y) _y = (y); \
			   _x < _y ? _x : _y; })
#define max(x, y)	({ __typeof__(x) _x = (x); __typeof__(y) _y = (y); \
			   _x > _y ? _x : _y; })
#define min_t(t, x, y)	({ t _x = (x); t _y = (y); _x < _y ? _x : _y; })
#define max_t(t, x, y)	({ t _x = (x); t _y = (y); _x > _y ? _x : _y; })
#define clamp(v, lo, hi)	min(max(v, lo), hi)
#define clamp_t(t, v, lo, hi)	min_t(t, max_t(t, v, lo), hi)
#define clamp_val(v, lo, hi)	clamp_t(__typeof__(v), v, lo, hi)
#ifndef DIV_ROUND_UP
#define DIV_ROUND_UP(n, d)	(((n) + (d) - 1) / (d))
#endif
#define DIV_ROUND_CLOSEST(x, d)	({ __typeof__(x) _x = (x); __typeof__(d) _d = (d); \
	(((_x) > 0) == ((_d) > 0)) ? (((_x) + ((_d) / 2)) / (_d)) : \
	(((_x) - ((_d) / 2)) / (_d)); })
#define do_div(n, base)	({ u32 __rem = (u32)((n) % (base)); (n) /= (base); __rem; })
#define div_s64(a, b)	((s64)(a) / (s64)(b))
#define lower_32_bits(n)	((u32)(n))
#define upper_32_bits(n)	((u32)(((u64)(n)) >> 32))
unsigned long int_sqrt(unsigned long);

/* --- byte order --- */
#define cpu_to_le16(x)	htole16(x)
#define cpu_to_le32(x)	htole32(x)
#define cpu_to_le64(x)	htole64(x)
#define le16_to_cpu(x)	le16toh(x)
#define le32_to_cpu(x)	le32toh(x)
#define le64_to_cpu(x)	le64toh(x)
#define cpu_to_be16(x)	htobe16(x)
#define cpu_to_be32(x)	htobe32(x)
#define be16_to_cpu(x)	be16toh(x)
#define be32_to_cpu(x)	be32toh(x)

/* --- diagnostics --- */
#define printk(...)	printf(__VA_ARGS__)
#define KERN_ERR	""
#define KERN_WARNING	""
#define KERN_INFO	""
#define KERN_DEBUG	""
#define pr_err(...)	printf("bwn: " __VA_ARGS__)
#define pr_warn(...)	printf("bwn: " __VA_ARGS__)
#define pr_info(...)	printf("bwn: " __VA_ARGS__)
#define pr_debug(...)	do { } while (0)
#define WARN_ON(x)	({ int __w = !!(x);				\
	if (__w) printf("bwn: WARN_ON(%s) at %s:%d\n", #x, __FILE__, __LINE__); \
	__w; })
#define WARN_ON_ONCE(x)	WARN_ON(x)
#define WARN(x, ...)	({ int __w = !!(x); if (__w) printf("bwn: " __VA_ARGS__); __w; })
#define BUG_ON(x)	KASSERT(!(x))
#define BUG()		panic("bwn: BUG at %s:%d", __FILE__, __LINE__)

/* --- time --- */
#define udelay(x)	DELAY(x)
#define ndelay(x)	DELAY(1)
#define mdelay(x)	DELAY((x) * 1000)
#define msleep(x)	DELAY((x) * 1000)
#define usleep_range(a, b)	DELAY(a)
#define might_sleep()	do { } while (0)
#define cpu_relax()	do { } while (0)
#define HZ		hz
#define jiffies		((unsigned long)getticks())
#define time_after(a, b)	((long)((b) - (a)) < 0)
#define time_before(a, b)	time_after(b, a)
#define msecs_to_jiffies(m)	((unsigned long)mstohz(m))
#define round_jiffies(j)	(j)

/* --- memory --- */
#define GFP_KERNEL	0
#define GFP_ATOMIC	0
static inline void *kzalloc(size_t n, gfp_t f)
{ return kern_malloc(n, M_WAITOK | M_ZERO); }
static inline void *kmalloc(size_t n, gfp_t f)
{ return kern_malloc(n, M_WAITOK); }
static inline void *kcalloc(size_t n, size_t s, gfp_t f)
{ return kern_malloc(n * s, M_WAITOK | M_ZERO); }
static inline void kfree(const void *p)
{ if (p != NULL) kern_free(__UNCONST(p)); }

/* --- atomics / barriers --- */
typedef struct { volatile int counter; } atomic_t;
#define atomic_read(a)		((a)->counter)
#define atomic_set(a, v)	((a)->counter = (v))
#define atomic_inc(a)		atomic_inc_uint((volatile unsigned *)&(a)->counter)
#define atomic_dec(a)		atomic_dec_uint((volatile unsigned *)&(a)->counter)
#define smp_wmb()	membar_producer()
#define smp_rmb()	membar_consumer()
#define wmb()		membar_producer()
#define rmb()		membar_consumer()
#define mb()		membar_sync()

/*
 * Locks. b43's mutexes and spinlocks are no-ops (spin_lock_irqsave only
 * raises to splnet): its control path runs under the kernel lock, and the
 * MPSAFE data path is serialised by struct bwn_b43's lock (bwn_os.h).
 */
struct mutex { int m_dummy; };
typedef int spinlock_t;
#define mutex_lock(m)		do { } while (0)
#define mutex_unlock(m)		do { } while (0)
#define mutex_init(m)		do { } while (0)
#define lockdep_assert_held(m)	do { } while (0)
#define spin_lock_init(l)	do { } while (0)
#define spin_lock_irqsave(l, f)	do { (f) = splnet(); } while (0)
#define spin_unlock_irqrestore(l, f)	splx(f)
#define spin_lock(l)		do { } while (0)
#define spin_unlock(l)		do { } while (0)

/* --- work (queued work is not used on the bring-up path) --- */
struct work_struct { void (*func)(struct work_struct *); };
struct delayed_work { struct work_struct work; };

/* --- misc --- */
#define ETH_ALEN	6
#ifndef container_of
#define container_of(p, t, m)	((t *)((char *)(p) - offsetof(t, m)))
#endif

struct firmware {
	size_t		size;
	const u8	*data;
};

/* lib/math/cordic.c */
#define CORDIC_ANGLE_GEN	39797
#define CORDIC_PRECISION_SHIFT	16
#define CORDIC_NUM_ITER	(CORDIC_PRECISION_SHIFT + 2)
#define CORDIC_FIXED(X)	((s32)((X) << CORDIC_PRECISION_SHIFT))
#define CORDIC_FLOAT(X)	(((X) >= 0) \
		? ((((X) >> (CORDIC_PRECISION_SHIFT - 1)) + 1) >> 1) \
		: -((((-(X)) >> (CORDIC_PRECISION_SHIFT - 1)) + 1) >> 1))
struct cordic_iq {
	s32 i;
	s32 q;
};
struct cordic_iq cordic_calc_iq(s32 theta);

#endif /* BWN_LINUX_H */
