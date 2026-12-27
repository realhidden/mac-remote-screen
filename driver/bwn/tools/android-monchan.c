/* Qualcomm Android monitor-channel helper, no libnl/iw dependency.
 * Usage: android-monchan wlan0 [CHANNEL]
 * Without CHANNEL, list private wireless ioctls. With CHANNEL (1..14),
 * resolve setMonChan and its two-int parent from SIOCGIWPRIV, then set
 * 20 MHz capture bandwidth. Requires existing root access and an already
 * active monitor-mode interface; this tool does not change con_mode.
 * Build with the NDK aarch64-linux-android28-clang, then run via su.
 * Verified on the test phone with con_mode=4 and channel6 radiotap frames.
 */
#include <linux/wireless.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    struct iwreq req = {0};
    struct iw_priv_args args[256];
    int fd, i, count;
    if ((argc != 2 && argc != 3) || strlen(argv[1]) >= IFNAMSIZ) {
        fputs("usage: android-monchan INTERFACE [CHANNEL_1_TO_14]\n", stderr);
        return 2;
    }
    fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) { perror("socket"); return 1; }
    strcpy(req.ifr_name, argv[1]);
    req.u.data.pointer = args;
    req.u.data.length = 256;
    if (ioctl(fd, SIOCGIWPRIV, &req)) { perror("SIOCGIWPRIV"); return 1; }
    count = req.u.data.length;
    for (i = 0; i < count && argc == 2; i++) {
        printf("%08x set=%04x get=%04x %.*s\n", args[i].cmd,
               args[i].set_args, args[i].get_args, IFNAMSIZ, args[i].name);
    }
    if (argc == 3) {
        char *end;
        long channel = strtol(argv[2], &end, 10);
        int target = -1, parent = -1;
        int values[2];
        if (*end || end == argv[2] || channel < 1 || channel > 14) return 2;
        for (i = 0; i < count; i++)
            if (!strncmp(args[i].name, "setMonChan", IFNAMSIZ)) target = i;
        if (target < 0 || args[target].set_args != (IW_PRIV_TYPE_INT | IW_PRIV_SIZE_FIXED | 2)) {
            fputs("no two-int setMonChan command\n", stderr); return 1;
        }
        for (i = 0; i < count; i++)
            if (!args[i].name[0] && args[i].set_args == args[target].set_args &&
                args[i].get_args == 0 && args[i].cmd >= SIOCIWFIRSTPRIV) parent = i;
        if (parent < 0 || args[target].cmd >= SIOCIWFIRSTPRIV) return 1;
        memset(&req, 0, sizeof(req));
        strcpy(req.ifr_name, argv[1]);
        req.u.mode = args[target].cmd;
        values[0] = (int)channel; values[1] = 0; /* 20 MHz */
        memcpy(req.u.name + sizeof(int), values, sizeof(values));
        if (ioctl(fd, args[parent].cmd, &req)) { perror("setMonChan"); return 1; }
        printf("setMonChan %ld 0 succeeded\n", channel);
    }
    memset(&req, 0, sizeof(req));
    strcpy(req.ifr_name, argv[1]);
    if (!ioctl(fd, SIOCGIWFREQ, &req))
        printf("frequency m=%d e=%d channel=%u\n", req.u.freq.m, req.u.freq.e, req.u.freq.i);
    close(fd);
    return 0;
}
