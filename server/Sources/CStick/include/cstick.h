#pragma once
/// Open a disk for reading and writing through macOS's own /usr/libexec/authopen, which asks for
/// an administrator. A file descriptor, or -1: cancelled or refused.
int mrs_authopen(const char *path);
