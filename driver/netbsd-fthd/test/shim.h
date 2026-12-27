/* SPDX-License-Identifier: GPL-2.0-only */
/* Enough of the NetBSD kernel for fthd.c to run as a program. A tick (10 ms) takes 1 ms here. */
#include <sys/param.h>
#include <sys/queue.h>
#include <sys/mman.h>
#include <errno.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <time.h>
#include <unistd.h>

#undef PAGE_SIZE
#define PAGE_SIZE 4096
#undef KASSERT
#define KASSERT(x) do { if (!(x)) { printf("KASSERT %s:%d %s\n", __FILE__, __LINE__, #x); abort(); } } while (0)
#define CTASSERT(x) _Static_assert(x, #x)
#define __BIT(n) (1U << (n))
#undef __arraycount
#define __arraycount(a) (sizeof(a) / sizeof((a)[0]))
#undef roundup2
#define roundup2(x, m) (((x) + (m) - 1) & ~((m) - 1))
#undef __packed
#define __packed __attribute__((packed))
#define le16dec(p) ((uint16_t)((p)[0] | (p)[1] << 8))
#define le32dec(p) ((uint32_t)((p)[0] | (p)[1] << 8 | (p)[2] << 16 | (uint32_t)(p)[3] << 24))

enum { hz = 100 };
#define mstohz(ms) ((ms) / 10)
#undef DELAY
#define DELAY(us) ((void)0)
static inline void shim_ms(int ms) { usleep(ms * 1000); }
#define kpause(w, i, t, m) shim_ms(t)

typedef struct { pthread_mutex_t m; _Atomic(pthread_t) owner; } kmutex_t;
typedef pthread_cond_t kcondvar_t;
typedef pthread_t lwp_t_;
typedef struct { pthread_t t; } lwp_t;
#define mutex_init(l, t, i) pthread_mutex_init(&(l)->m, NULL)
#define mutex_destroy(l) pthread_mutex_destroy(&(l)->m)
static inline void mutex_enter(kmutex_t *l)
{
	KASSERT(l->owner != pthread_self());
	pthread_mutex_lock(&l->m);
	l->owner = pthread_self();
}
static inline void mutex_exit(kmutex_t *l)
{
	KASSERT(l->owner == pthread_self());
	l->owner = NULL;
	pthread_mutex_unlock(&l->m);
}
#define mutex_owned(l) ((l)->owner == pthread_self())
#define cv_init(c, n) pthread_cond_init(c, NULL)
#define cv_destroy(c) pthread_cond_destroy(c)
#define cv_signal(c) pthread_cond_signal(c)
#define cv_broadcast(c) pthread_cond_broadcast(c)
static inline int cv_timedwait(kcondvar_t *c, kmutex_t *l, int ticks)
{
	struct timespec ts;
	int e;

	clock_gettime(CLOCK_REALTIME, &ts);
	ts.tv_nsec += ticks * 1000000L;
	ts.tv_sec += ts.tv_nsec / 1000000000L;
	ts.tv_nsec %= 1000000000L;
	KASSERT(mutex_owned(l));
	l->owner = NULL;
	e = pthread_cond_timedwait(c, &l->m, &ts);
	l->owner = pthread_self();
	return e == ETIMEDOUT ? EWOULDBLOCK : 0;
}

/* Page-aligned and from mmap: freed memory faults, and page numbers fit in 32 bits. */
enum { KM_SLEEP };
extern atomic_int shim_allocs;
static inline void *kmem_zalloc(size_t n, int f)
{
	void *p = mmap(NULL, roundup2(n, 16384UL), PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);

	KASSERT(p != MAP_FAILED && (uintptr_t)p >> 44 == 0);
	shim_allocs++;
	return p;
}
#define kmem_alloc(n, f) kmem_zalloc(n, f)
static inline void kmem_free(void *p, size_t n)
{
	shim_allocs--;
	KASSERT(munmap(p, roundup2(n, 16384UL)) == 0);
}

#define PRI_NONE 0
#define KTHREAD_MPSAFE 1
#define KTHREAD_MUSTJOIN 2
struct shim_start { void (*f)(void *); void *a; };
static inline void *shim_tramp(void *v)
{
	struct shim_start s = *(struct shim_start *)v;

	free(v);
	s.f(s.a);
	return NULL;
}
static inline int kthread_create(int pri, int fl, void *ci, void (*f)(void *), void *a, lwp_t **lp,
    const char *fmt, ...)
{
	struct shim_start *s = malloc(sizeof(*s));

	*s = (struct shim_start){ f, a };
	*lp = malloc(sizeof(**lp));
	return pthread_create(&(*lp)->t, NULL, shim_tramp, s);
}
#define kthread_exit(n) return
static inline int kthread_join(lwp_t *l) { pthread_join(l->t, NULL); free(l); return 0; }

typedef struct device { const char *name; void *priv; struct device *parent; } *device_t;
typedef struct cfdata *cfdata_t;
typedef struct { int d; } pmf_qual_t;
#define device_private(d) ((d)->priv)
#define device_parent(d) ((d)->parent)
#define device_xname(d) ((d)->name)
#define device_is_a(d, n) (strcmp((d)->name, n) == 0)
#define CFATTACH_DECL_NEW(...)
#define pmf_device_register1(...) true
#define pmf_device_deregister(d) ((void)0)
#define pmf_get_platform(x) "MacBookAir7,2"
#define config_detach_children(d, f) 0

extern bool shim_quiet;
#define shim_print(d, ...) do { if (!shim_quiet) { printf("  %s: ", (d)->name); printf(__VA_ARGS__); } } while (0)
#define aprint_error_dev(d, ...) shim_print(d, __VA_ARGS__)
#define aprint_verbose_dev(d, ...) shim_print(d, __VA_ARGS__)
#define aprint_normal(...) ((void)0)
#define aprint_naive(...) ((void)0)

/* bus_space: the tag is the region. In sim.c. */
typedef int bus_space_tag_t, bus_space_handle_t;
typedef size_t bus_size_t;
typedef uint64_t bus_addr_t;
#define BUS_SPACE_BARRIER_WRITE 0
#define bus_space_barrier(...) atomic_thread_fence(memory_order_seq_cst)
uint32_t bus_space_read_4(int, int, uint32_t);
void bus_space_write_4(int, int, uint32_t, uint32_t);
uint8_t bus_space_read_1(int, int, uint32_t);
void bus_space_write_1(int, int, uint32_t, uint8_t);
#define bus_space_unmap(t, h, s) ((void)0)

typedef int bus_dma_tag_t;
typedef struct { struct { bus_addr_t ds_addr; size_t ds_len; } dm_segs[1024]; int dm_nsegs; } *bus_dmamap_t;
enum { BUS_DMA_WAITOK = 0, BUS_DMA_READ = 0, BUS_DMASYNC_PREREAD, BUS_DMASYNC_POSTREAD };
#define bus_dmamap_sync(...) atomic_thread_fence(memory_order_seq_cst)
static inline int bus_dmamap_create(int t, size_t s, int n, size_t m, size_t b, int f, bus_dmamap_t *mp)
{
	shim_allocs++;
	*mp = calloc(1, sizeof(**mp));
	return 0;
}
#define bus_dmamap_destroy(t, m) (shim_allocs--, free(m))
#define bus_dmamap_unload(t, m) ((m)->dm_nsegs = 0)
static inline int bus_dmamap_load(int t, bus_dmamap_t m, void *p, size_t n, void *pr, int f)
{
	for (m->dm_nsegs = 0; n > 0; m->dm_nsegs++) {
		size_t l = MIN(n, 4096);

		m->dm_segs[m->dm_nsegs].ds_addr = (uintptr_t)p;
		m->dm_segs[m->dm_nsegs].ds_len = l;
		p = (char *)p + l;
		n -= l;
	}
	return 0;
}

typedef int pci_chipset_tag_t, pcitag_t, pci_intr_handle_t;
typedef uint32_t pcireg_t;
struct pci_attach_args {
	int pa_pc, pa_tag, pa_bus, pa_device, pa_function, pa_dmat, pa_dmat64;
	pcireg_t pa_id;
};
struct ppb_softc { int sc_pc, sc_tag; };
#define PCI_VENDOR(id) ((id) & 0xffff)
#define PCI_PRODUCT(id) ((id) >> 16)
#define PCI_ID_REG 0
#define PCI_COMMAND_STATUS_REG 4
#define PCI_COMMAND_MEM_ENABLE 2
#define PCI_COMMAND_MASTER_ENABLE 4
#define PCI_PMCSR_STATE_D0 0
#define PCI_CAP_PCIEXPRESS 0x10
#define PCIE_LCSR 0x10
#define PCIE_LCSR_ASPM_L0S 1
#define PCIE_LCSR_ASPM_L1 2
#define PCIE_LCSR_ENCLKPM 0x100
#define PCI_INTRSTR_LEN 64
#define PCI_INTR_MPSAFE 0
#define PCI_BAR(n) (0x10 + 4 * (n))
#define IPL_NONE 0
#define IPL_VM 0
#define MUTEX_DEFAULT 0
pcireg_t pci_conf_read(int, int, int);
void pci_conf_write(int, int, int, pcireg_t);
#define pci_set_powerstate(...) 0
static inline int pci_get_capability(int pc, int tag, int cap, int *off, pcireg_t *v) { *off = 0xac; return 1; }
#define pci_dma64_available(pa) 1
#define pci_mapreg_type(...) 0
#define pci_mapreg_map(pa, bar, ty, fl, t, h, b, s) (*(t) = ((bar) - 0x10) / 8, *(h) = 0, \
    *(s) = *(t) == 0 ? 0x10000 : *(t) == 1 ? 0x10000000 : 0x100000, 0)
static inline int pci_msi_alloc_exact(const void *pa, int **p, int n) { *p = calloc(1, 4); return 0; }
#define pci_intr_release(pc, p, n) free(p)
#define pci_intr_setattr(...) ((void)0)
#define pci_intr_string(...) "msi"
void *pci_intr_establish_xname(int, int, int, int (*)(void *), void *, const char *);
#define pci_intr_disestablish(pc, ih) ((void)0)

typedef struct { uint8_t *d; size_t n; } *firmware_handle_t;
int firmware_open(const char *, const char *, firmware_handle_t *);
#define firmware_get_size(h) ((off_t)(h)->n)
#define firmware_malloc(n) malloc(n)
#define firmware_free(p, n) free(p)
#define firmware_read(h, o, p, n) (memcpy(p, (h)->d, n), 0)
#define firmware_close(h) (free((h)->d), free(h))

typedef int ACPI_STATUS;
typedef struct { int Type; struct { uint64_t Value; } Integer; } ACPI_OBJECT;
typedef struct { int Count; ACPI_OBJECT *Pointer; } ACPI_OBJECT_LIST;
typedef struct { size_t Length; void *Pointer; } ACPI_BUFFER;
struct acpi_devnode { int ad_handle; };
enum { ACPI_ALLOCATE_BUFFER, ACPI_TYPE_INTEGER };
static struct acpi_devnode shim_node;
#define acpi_pcidev_find(...) (&shim_node)
static inline int AcpiEvaluateObject(int h, const char *m, ACPI_OBJECT_LIST *a, ACPI_BUFFER *b)
{
	ACPI_OBJECT *o = calloc(1, sizeof(*o));

	o->Type = ACPI_TYPE_INTEGER;
	b->Pointer = o;
	return 0;
}
#define ACPI_FAILURE(r) ((r) != 0)
#define ACPI_SUCCESS(r) ((r) == 0)
#define AcpiFormatException(r) "?"
#define ACPI_FREE(p) free(p)

enum { VIDEO_FORMAT_YUY2 = 1, VIDEO_COLOR_PRIMARIES_UNSPECIFIED = 0, VIDEO_INTERLACE_OFF = 0 };
struct video_format {
	int pixel_format;
	uint32_t width, height;
	uint8_t aspect_x, aspect_y;
	uint32_t sample_size, stride;
	struct { int primaries; } color;
	uint8_t interlace_flags;
	uint32_t priv;
};
struct video_fract { uint32_t numerator, denominator; };
struct video_payload { const uint8_t *data; size_t size; int frameno; bool end_of_frame; };
struct video_hw_if {
	int (*open)(void *, int);
	void (*close)(void *);
	const char *(*get_devname)(void *);
	const char *(*get_businfo)(void *);
	int (*enum_format)(void *, uint32_t, struct video_format *);
	int (*get_format)(void *, struct video_format *);
	int (*set_format)(void *, struct video_format *);
	int (*try_format)(void *, struct video_format *);
	int (*start_transfer)(void *);
	int (*stop_transfer)(void *);
	int (*get_framerate)(void *, struct video_fract *);
	int (*set_framerate)(void *, struct video_fract *);
};
extern const struct video_hw_if *shim_hw;
#define video_attach_mi(hw, d, sc) (shim_hw = (hw), (d))
void video_submit_payload(device_t, const struct video_payload *);
