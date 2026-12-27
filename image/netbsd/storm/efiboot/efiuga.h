#ifndef EFIUGA_H
#define EFIUGA_H
struct btinfo_framebuffer;
int efi_uga_framebuffer(struct btinfo_framebuffer *);
void efi_gop_verify(void *, struct btinfo_framebuffer *, int);
void efi_fb_mark(int, uint32_t);
void efi_spin(u_int);
#endif
