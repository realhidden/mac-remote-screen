/* tcpburst [-s PORT | HOST PORT MB [KBSIZE]]: crude TCP throughput probe.
 * client: connect HOST:PORT, stream MB megabytes in KBSIZE chunks, print MB/s.
 * server (-s): accept one connection, read+count until EOF, print MB/s. */
#include <arpa/inet.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

static double
now(void)
{
	struct timeval tv;

	gettimeofday(&tv, 0);
	return tv.tv_sec + tv.tv_usec / 1e6;
}

int
main(int argc, char **argv)
{
	char *buf;
	int fd, kb = 16;
	long mb;
	double t0, dt;
	struct sockaddr_in sa;

	if (argc > 2 && !strcmp(argv[1], "-s")) {
		int l = socket(AF_INET, SOCK_STREAM, 0);
		struct sockaddr_in la;
		socklen_t sl = sizeof(la);
		long long total = 0;
		ssize_t n;

		memset(&la, 0, sizeof(la));
		la.sin_family = AF_INET;
		la.sin_addr.s_addr = INADDR_ANY;
		la.sin_port = htons(atoi(argv[2]));
		if (bind(l, (void *)&la, sizeof(la)) || listen(l, 1)) {
			perror("bind/listen");
			return 1;
		}
		fd = accept(l, (void *)&sa, &sl);
		buf = malloc(65536);
		t0 = now();
		while ((n = read(fd, buf, 65536)) > 0)
			total += n;
		dt = now() - t0;
		printf("rx %lld bytes in %.3fs = %.2f Mbps\n", total, dt,
		    total * 8 / dt / 1e6);
		return 0;
	}
	if (argc < 4) {
		fprintf(stderr, "usage: tcpburst [-s PORT | HOST PORT MB [KB]]\n");
		return 2;
	}
	mb = atol(argv[3]);
	if (argc > 4)
		kb = atoi(argv[4]);
	if (kb < 1 || kb > 64)
		kb = 16;
	fd = socket(AF_INET, SOCK_STREAM, 0);
	memset(&sa, 0, sizeof(sa));
	sa.sin_family = AF_INET;
	sa.sin_port = htons(atoi(argv[2]));
	if (!inet_pton(AF_INET, argv[1], &sa.sin_addr)) {
		fprintf(stderr, "bad host %s (use v4)\n", argv[1]);
		return 2;
	}
	if (connect(fd, (void *)&sa, sizeof(sa))) {
		perror("connect");
		return 1;
	}
	buf = malloc(kb * 1024);
	memset(buf, 0x61, kb * 1024);
	t0 = now();
	for (long i = 0; i < mb; i++)
		for (int off = 0; off < 1024; off += kb) {
			ssize_t w = 0, n;

			while (w < kb * 1024) {
				n = write(fd, buf + w, kb * 1024 - w);
				if (n <= 0) {
					perror("write");
					return 1;
				}
				w += n;
			}
		}
	shutdown(fd, SHUT_WR);
	read(fd, buf, 1);
	dt = now() - t0;
	printf("tx %ld MB in %.3fs = %.2f Mbps\n", mb, dt,
	    mb * 1024.0 * 1024 * 8 / dt / 1e6);
	return 0;
}
