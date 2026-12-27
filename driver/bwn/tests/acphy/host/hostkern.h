/* Just enough of the NetBSD kernel environment to compile the b43 PHY code on a host. */
#ifndef HOSTKERN_H
#define HOSTKERN_H
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include <string.h>
#include <stdio.h>
#include <stdlib.h>
#include <errno.h>
typedef unsigned int u_int;
#undef __unused
#define __unused	__attribute__((__unused__))
#ifndef __printflike
#define __printflike(a, b) __attribute__((__format__(__printf__, a, b)))
#endif
#undef __packed
#undef __aligned
#define __packed __attribute__((__packed__))
#define __aligned(x) __attribute__((__aligned__(x)))
#define __arraycount(a)	(sizeof(a) / sizeof((a)[0]))
#define __predict_true(x)	__builtin_expect(!!(x), 1)
#define __predict_false(x)	__builtin_expect(!!(x), 0)
#define __UNCONST(a)	((void *)(uintptr_t)(const void *)(a))
#ifndef MIN
#define MIN(a, b)	((a) < (b) ? (a) : (b))
#define MAX(a, b)	((a) > (b) ? (a) : (b))
#endif
#define KASSERT(x)	do { if (!(x)) { fprintf(stderr, "KASSERT %s\n", #x); abort(); } } while (0)
#define panic(...)	do { fprintf(stderr, __VA_ARGS__); abort(); } while (0)
#define popcount32(x)	__builtin_popcount(x)
#define fls32(x)	((x) ? 32 - __builtin_clz(x) : 0)
#define M_WAITOK 0
#define M_ZERO 1
#define kern_malloc(n, f)	calloc(1, (n))
#define kern_free(p)	free(p)
void host_delay(unsigned long);
#define DELAY(x)	host_delay(x)
#define getticks()	0
#define mstohz(x)	(x)
#define hz		100
static inline int splnet(void) { return 0; }
static inline void splx(int s) { (void)s; }
#define membar_producer()	do { } while (0)
#define membar_consumer()	do { } while (0)
#define membar_sync()	do { } while (0)
#define atomic_inc_uint(p)	(++*(p))
#define atomic_dec_uint(p)	(--*(p))
#undef bswap16
#undef bswap32
#define bswap16(x)	__builtin_bswap16(x)
#define bswap32(x)	__builtin_bswap32(x)
#undef htole16
#undef htole32
#undef htole64
#undef le16toh
#undef le32toh
#undef le64toh
#undef htobe16
#undef htobe32
#undef be16toh
#undef be32toh
#define htole16(x) (x)
#define htole32(x) (x)
#define htole64(x) (x)
#define le16toh(x) (x)
#define le32toh(x) (x)
#define le64toh(x) (x)
#define htobe16(x) __builtin_bswap16(x)
#define htobe32(x) __builtin_bswap32(x)
#define be16toh(x) __builtin_bswap16(x)
#define be32toh(x) __builtin_bswap32(x)
static inline uint16_t be16dec(const void *p) { const uint8_t *b = p; return b[0] << 8 | b[1]; }
static inline uint32_t be32dec(const void *p) { const uint8_t *b = p; return (uint32_t)b[0] << 24 | b[1] << 16 | b[2] << 8 | b[3]; }
static inline uint16_t le16dec(const void *p) { const uint8_t *b = p; return b[1] << 8 | b[0]; }
static inline uint32_t le32dec(const void *p) { const uint8_t *b = p; return (uint32_t)b[3] << 24 | b[2] << 16 | b[1] << 8 | b[0]; }
/* bus types, only ever members of structs here */
typedef void *bus_dma_tag_t, *bus_dmamap_t, *bus_space_tag_t;
typedef uintptr_t bus_space_handle_t;
typedef size_t bus_size_t;
typedef struct { uint64_t ds_addr; size_t ds_len; } bus_dma_segment_t;
#endif
