/* live PID SECS: where the process is and the link register, 333 times a second, by the module */
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <unistd.h>
#include <sys/sysctl.h>
int main(int c, char **v) { int p = atoi(v[1]), z = 0, n; static uint32_t b[12000], r[12000]; size_t l = sizeof b, m = sizeof r, k = sizeof n;
	if (sysctlbyname("hw.mrspmc.pid", NULL, NULL, &p, 4)) return perror("pid"), 1; sleep(atoi(v[2]));
	sysctlbyname("hw.mrspmc.npc", &n, &k, NULL, 0); if (sysctlbyname("hw.mrspmc.pcs", b, &l, NULL, 0)) return perror("pcs"), 1; if (sysctlbyname("hw.mrspmc.lrs", r, &m, NULL, 0)) return perror("lrs"), 1; sysctlbyname("hw.mrspmc.pid", NULL, NULL, &z, 4);
	for (int i = 0; i < n; i++) printf("%x %x\n", b[i], r[i]); return 0; }
