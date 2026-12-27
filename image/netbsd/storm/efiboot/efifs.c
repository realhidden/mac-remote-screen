/*
 * efifs: read files through the firmware's EFI_SIMPLE_FILE_SYSTEM_PROTOCOL on the
 * volume the loader itself was started from.
 *
 * Why: Apple's firmware reads HFS+ (that is how it finds boot.efi on a blessed
 * folder) and hands that volume to the loader as a plain file system. So a stick
 * with an HFS+ volume needs no HFS+ driver in the loader, only this shim.
 * It also works for any other volume the firmware understands (FAT on the ESP).
 *
 * Read-only, whole-file open by path ("/netbsd", "\\netbsd").
 *
 * The file is read into memory in one pass at open, and reads and seeks are served
 * from there. libsa's gunzip pulls the kernel through in small pieces, and each one
 * as its own firmware Read on the stick took 41.8 s for a 5.5 MB netbsd.gz on the
 * MacBookAir7,2 (boot trace, hw.mrs.boottrace).
 *
 * An xz stream (netbsd.xz: fewer bytes off the stick, more CPU) is decompressed right there,
 * so the rest of the loader reads a plain kernel. xz-embedded, single call, x86 BCJ.
 */
#include <lib/libsa/stand.h>
#include <sys/stat.h>
#include <efi.h>
#include <efilib.h>
#include "efiboot.h"
#include "efifs.h"
#include "xz_config.h"

static EFI_GUID sfs_guid = EFI_SIMPLE_FILE_SYSTEM_PROTOCOL_GUID;
static EFI_GUID finfo_guid = EFI_FILE_INFO_ID;

struct efifs_netfile efifs_net[2], efifs_setup;

static struct efifs_netfile *
net_find(const char *path)
{
	size_t i;

	while (*path == '/')
		path++;
	for (i = 0; i < __arraycount(efifs_net); i++)
		if (efifs_net[i].data != 0 && strcmp(efifs_net[i].name, path) == 0)
			return &efifs_net[i];
	return NULL;
}

struct efifs_file {
	EFI_FILE_HANDLE fh;		/* NULL: a file from the network */
	UINT64 size;
	UINT64 pos;
	EFI_PHYSICAL_ADDRESS data;	/* the whole file, or 0: read through fh */
	UINTN pages;
};

#define EFIFS_CHUNK	(4 * 1024 * 1024)
#define EFIFS_XZ_MAX	(96 * 1024 * 1024)	/* the largest kernel to unpack */

static const UINT8 xz_magic[6] = { 0xfd, '7', 'z', 'X', 'Z', 0x00 };

/* Replace an xz file's bytes with its contents; leave them alone on any failure. */
static void
unxz(struct efifs_file *e)
{
	EFI_PHYSICAL_ADDRESS out;
	UINTN pages = EFI_SIZE_TO_PAGES(EFIFS_XZ_MAX);
	struct xz_dec *d;
	struct xz_buf b;
	enum xz_ret r;

	if (e->data == 0 || e->size < sizeof(xz_magic) ||
	    memcmp((void *)(uintptr_t)e->data, xz_magic, sizeof(xz_magic)) != 0)
		return;
	if (EFI_ERROR(uefi_call_wrapper(BS->AllocatePages, 4, AllocateAnyPages,
	    EfiLoaderData, pages, &out)))
		return;
	xz_crc32_init();
	if ((d = xz_dec_init(XZ_SINGLE, 0)) == NULL) {
		uefi_call_wrapper(BS->FreePages, 2, out, pages);
		return;
	}
	b.in = (const uint8_t *)(uintptr_t)e->data;
	b.in_pos = 0;
	b.in_size = e->size;
	b.out = (uint8_t *)(uintptr_t)out;
	b.out_pos = 0;
	b.out_size = EFIFS_XZ_MAX;
	r = xz_dec_run(d, &b);
	xz_dec_end(d);
	if (r != XZ_STREAM_END) {
		printf("efifs: xz error %d\n", (int)r);
		uefi_call_wrapper(BS->FreePages, 2, out, pages);
		return;
	}
	uefi_call_wrapper(BS->FreePages, 2, e->data, e->pages);
	e->data = out;
	e->pages = pages;
	e->size = b.out_pos;
}

/* The whole file into pages of its own (the loader's heap is small). */
static void
slurp(struct efifs_file *e)
{
	UINT8 *p;
	UINT64 off;
	UINTN n;

	if (e->size == 0)
		return;
	e->pages = EFI_SIZE_TO_PAGES(e->size);
	if (EFI_ERROR(uefi_call_wrapper(BS->AllocatePages, 4, AllocateAnyPages,
	    EfiLoaderData, e->pages, &e->data))) {
		e->data = 0;
		return;
	}
	p = (UINT8 *)(uintptr_t)e->data;
	for (off = 0; off < e->size; off += n) {
		n = e->size - off < EFIFS_CHUNK ? e->size - off : EFIFS_CHUNK;
		if (EFI_ERROR(uefi_call_wrapper(e->fh->Read, 3, e->fh, &n, p + off)) ||
		    n == 0) {
			uefi_call_wrapper(BS->FreePages, 2, e->data, e->pages);
			e->data = 0;
			uefi_call_wrapper(e->fh->SetPosition, 2, e->fh, 0);
			return;
		}
	}
}

static EFI_FILE_HANDLE
volume_root(void)
{
	EFI_SIMPLE_FILE_SYSTEM_PROTOCOL *sfs;
	EFI_FILE_HANDLE root;

	if (efi_li == NULL || efi_li->DeviceHandle == NULL)
		return NULL;
	if (EFI_ERROR(uefi_call_wrapper(BS->HandleProtocol, 3,
	    efi_li->DeviceHandle, &sfs_guid, (void **)&sfs)))
		return NULL;
	if (EFI_ERROR(uefi_call_wrapper(sfs->OpenVolume, 2, sfs, &root)))
		return NULL;
	return root;
}

static EFI_FILE_HANDLE
open_path(const char *path)
{
	CHAR16 wpath[256];
	EFI_FILE_HANDLE root, fh;
	size_t i;

	if ((root = volume_root()) == NULL)
		return NULL;
	for (i = 0; path[i] != '\0' && i < __arraycount(wpath) - 1; i++)
		wpath[i] = path[i] == '/' ? L'\\' : (CHAR16)(unsigned char)path[i];
	wpath[i] = 0;
	if (EFI_ERROR(uefi_call_wrapper(root->Open, 5, root, &fh, wpath,
	    EFI_FILE_MODE_READ, 0)))
		fh = NULL;
	uefi_call_wrapper(root->Close, 1, root);
	return fh;
}

/* Does the boot volume hold this file? */
int
efifs_exists(const char *path)
{
	EFI_FILE_HANDLE fh;

	if (net_find(path) != NULL)
		return 1;
	if ((fh = open_path(path)) == NULL)
		return 0;
	uefi_call_wrapper(fh->Close, 1, fh);
	return 1;
}

__compactcall int
efifs_open(const char *path, struct open_file *f)
{
	struct efifs_file *e;
	struct efifs_netfile *nf = net_find(path);
	EFI_FILE_HANDLE fh = nf != NULL ? NULL : open_path(path);
	UINT8 buf[512];
	UINTN len = sizeof(buf);
	EFI_FILE_INFO *info = (EFI_FILE_INFO *)buf;

	if (nf != NULL) {
		if ((e = alloc(sizeof(*e))) == NULL)
			return ENOMEM;
		memset(e, 0, sizeof(*e));
		e->data = nf->data;
		e->size = nf->size;
		e->pages = nf->pages;
		unxz(e);
		/* Behind the file system, which does not look there; unpacking left room. */
		if (nf == &efifs_net[1] && efifs_setup.data != 0 &&
		    e->size + efifs_setup.size <= (UINT64)e->pages * EFI_PAGE_SIZE) {
			memcpy((UINT8 *)(uintptr_t)e->data + e->size, (void *)(uintptr_t)efifs_setup.data, efifs_setup.size);
			e->size += efifs_setup.size;
			efifs_setup.data = 0;
		}
		/* Opened more than once (exec.c asks for its size first): keep what was unpacked. */
		nf->data = e->data;
		nf->size = e->size;
		nf->pages = e->pages;
		f->f_fsdata = e;
		return 0;
	}
	if (fh == NULL)
		return ENOENT;
	if (EFI_ERROR(uefi_call_wrapper(fh->GetInfo, 4, fh, &finfo_guid, &len, buf))) {
		uefi_call_wrapper(fh->Close, 1, fh);
		return EIO;
	}
	if ((e = alloc(sizeof(*e))) == NULL) {
		uefi_call_wrapper(fh->Close, 1, fh);
		return ENOMEM;
	}
	e->fh = fh;
	e->size = info->FileSize;
	e->pos = 0;
	slurp(e);
	unxz(e);
	f->f_fsdata = e;
	return 0;
}

__compactcall int
efifs_close(struct open_file *f)
{
	struct efifs_file *e = f->f_fsdata;

	if (e != NULL) {
		if (e->fh != NULL) {
			if (e->data != 0)
				uefi_call_wrapper(BS->FreePages, 2, e->data, e->pages);
			uefi_call_wrapper(e->fh->Close, 1, e->fh);
		}
		dealloc(e, sizeof(*e));
		f->f_fsdata = NULL;
	}
	return 0;
}

__compactcall int
efifs_read(struct open_file *f, void *buf, size_t size, size_t *resid)
{
	struct efifs_file *e = f->f_fsdata;
	UINTN n = size;

	if (e->data != 0) {
		if (e->pos >= e->size)
			n = 0;
		else if (n > e->size - e->pos)
			n = e->size - e->pos;
		memcpy(buf, (UINT8 *)(uintptr_t)e->data + e->pos, n);
		e->pos += n;
		*resid = size - n;
		return 0;
	}
	if (EFI_ERROR(uefi_call_wrapper(e->fh->Read, 3, e->fh, &n, buf)))
		return EIO;
	*resid = size - n;
	return 0;
}

__compactcall int
efifs_write(struct open_file *f, void *buf, size_t size, size_t *resid)
{
	return EROFS;
}

__compactcall off_t
efifs_seek(struct open_file *f, off_t offset, int where)
{
	struct efifs_file *e = f->f_fsdata;
	UINT64 pos;

	if (e->data != 0)
		pos = e->pos;
	else if (EFI_ERROR(uefi_call_wrapper(e->fh->GetPosition, 2, e->fh, &pos)))
		return -1;
	switch (where) {
	case SEEK_SET: pos = offset; break;
	case SEEK_CUR: pos += offset; break;
	case SEEK_END: pos = e->size + offset; break;
	default: errno = EINVAL; return -1;
	}
	if (e->data != 0) {
		e->pos = pos;
		return (off_t)pos;
	}
	if (EFI_ERROR(uefi_call_wrapper(e->fh->SetPosition, 2, e->fh, pos)))
		return -1;
	return (off_t)pos;
}

__compactcall int
efifs_stat(struct open_file *f, struct stat *sb)
{
	struct efifs_file *e = f->f_fsdata;

	memset(sb, 0, sizeof(*sb));
	sb->st_mode = S_IFREG | 0444;
	sb->st_size = e->size;
	return 0;
}

__compactcall void
efifs_ls(struct open_file *f, const char *pattern)
{
}

struct fs_ops efifs_ops = FS_OPS(efifs);
