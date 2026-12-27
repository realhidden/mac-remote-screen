#ifndef EFIFS_H
#define EFIFS_H
FS_DEF(efifs);
extern struct fs_ops efifs_ops;
int efifs_exists(const char *);

/* Started over the network (efinetload.c): the two files it fetched, instead of a volume. */
struct efifs_netfile {
	char name[24];
	EFI_PHYSICAL_ADDRESS data;
	UINT64 size;
	UINTN pages;
};
extern struct efifs_netfile efifs_net[2];
/* The Mac app's settings for this machine (client/src/setup.rs), put behind the root. */
extern struct efifs_netfile efifs_setup;
int efinet_wanted(void);
int efinet_load(const char *, const char *);
#endif
