/*
 * xz-embedded (vendored from tukaani-project/xz-embedded v2024-12-30, 0BSD, see COPYING)
 * configured for the NetBSD EFI loader: single-call decoding into a caller's buffer, the
 * x86 BCJ filter, libsa's allocator. efifs.c uses it to decompress netbsd.xz in memory.
 * xz_config.upstream.h is upstream's userspace version, kept for reference.
 */
#ifndef XZ_CONFIG_H
#define XZ_CONFIG_H

#include <lib/libsa/stand.h>

#define XZ_DEC_SINGLE
#define XZ_DEC_X86

#include "xz.h"

/* libsa's dealloc() wants the size back: keep it in front of the block */
static inline void *
xz_alloc(size_t n)
{
	size_t *p = alloc(n + sizeof(size_t));

	if (p == NULL)
		return NULL;
	*p = n;
	return p + 1;
}

static inline void
xz_free(void *v)
{
	size_t *p;

	if (v == NULL)
		return;
	p = (size_t *)v - 1;
	dealloc(p, *p + sizeof(size_t));
}

#define kmalloc(size, flags) xz_alloc(size)
#define kfree(ptr) xz_free(ptr)
#define vmalloc(size) xz_alloc(size)
#define vfree(ptr) xz_free(ptr)

#define memeq(a, b, size) (memcmp(a, b, size) == 0)
#define memzero(buf, size) memset(buf, 0, size)

#ifndef min
#	define min(x, y) ((x) < (y) ? (x) : (y))
#endif
#define min_t(type, x, y) min(x, y)

#ifndef fallthrough
#	define fallthrough __attribute__((__fallthrough__))
#endif

/* <sys/cdefs.h> has one without "inline", which gcc refuses (-Werror) on xz's static functions */
#undef __always_inline
#define __always_inline inline __attribute__((__always_inline__))

static inline uint32_t
get_unaligned_le32(const uint8_t *buf)
{
	return (uint32_t)buf[0] | ((uint32_t)buf[1] << 8) |
	    ((uint32_t)buf[2] << 16) | ((uint32_t)buf[3] << 24);
}

static inline uint32_t
get_unaligned_be32(const uint8_t *buf)
{
	return ((uint32_t)buf[0] << 24) | ((uint32_t)buf[1] << 16) |
	    ((uint32_t)buf[2] << 8) | (uint32_t)buf[3];
}

static inline void
put_unaligned_le32(uint32_t val, uint8_t *buf)
{
	buf[0] = (uint8_t)val;
	buf[1] = (uint8_t)(val >> 8);
	buf[2] = (uint8_t)(val >> 16);
	buf[3] = (uint8_t)(val >> 24);
}

static inline void
put_unaligned_be32(uint32_t val, uint8_t *buf)
{
	buf[0] = (uint8_t)(val >> 24);
	buf[1] = (uint8_t)(val >> 16);
	buf[2] = (uint8_t)(val >> 8);
	buf[3] = (uint8_t)val;
}

#define get_le32 get_unaligned_le32
#define get_be32 get_unaligned_be32

#endif
