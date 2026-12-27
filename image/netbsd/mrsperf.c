/*
 * mrsperf - one number: how fast the appliance can pull bytes from the Mac.
 *
 * Built because verifying the TCP tuning needs a measurement, and the
 * measurement has to be the thing we actually care about. The symptom is
 * "the server sends 30 kB/s and the appliance receives 1.6 kB/s", so what
 * needs proving is a large one-directional TCP transfer over the same path,
 * not a round-trip latency and not a ping.
 *
 * Deliberately not iperf3: this has to cross-compile against the appliance's
 * sysroot with nothing but clang, and it only has to answer one question.
 *
 *   server:  mrsperf -l [port] [seconds]
 *   client:  mrsperf -c HOST [port] [seconds]
 *
 * The payload is a fixed pattern rather than zeros, so any middlebox that
 * compresses or that short-circuits zeros cannot flatter the result.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <errno.h>
#include <time.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <arpa/inet.h>
#include <sys/socket.h>

static double now(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec + ts.tv_nsec / 1e9;
}

/* Fill with a byte pattern that is not all zeroes. */
static void fill(unsigned char *b, size_t n) {
    for (size_t i = 0; i < n; i++)
        b[i] = (unsigned char)((i * 31u + 7u) & 0xff);
}

static int run_server(int port, double seconds) {
    int ls = socket(AF_INET, SOCK_STREAM, 0);
    if (ls < 0) { perror("socket"); return 1; }
    int one = 1;
    setsockopt(ls, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));
    struct sockaddr_in a;
    memset(&a, 0, sizeof(a));
    a.sin_family = AF_INET;
    a.sin_addr.s_addr = htonl(INADDR_ANY);
    a.sin_port = htons((uint16_t)port);
    if (bind(ls, (struct sockaddr *)&a, sizeof(a)) < 0) { perror("bind"); return 1; }
    if (listen(ls, 4) < 0) { perror("listen"); return 1; }
    printf("mrsperf listening on %d for %.0fs\n", port, seconds);
    fflush(stdout);

    int cs = accept(ls, NULL, NULL);
    if (cs < 0) { perror("accept"); return 1; }
    printf("client connected\n");
    fflush(stdout);

    static unsigned char buf[256 * 1024];
    fill(buf, sizeof(buf));
    double t0 = now(), last = t0;
    long long total = 0, last_total = 0;
    while (now() - t0 < seconds) {
        ssize_t n = send(cs, buf, sizeof(buf), 0);
        if (n <= 0) { if (errno == EINTR) continue; break; }
        total += n;
        double t = now();
        if (t - last >= 1.0) {
            /* Per-second rate, so a stall that recovers is visible rather
             * than averaged away into a respectable-looking total. */
            printf("  %.1f kB/s (total %.0f kB)\n",
                   (total - last_total) / (t - last) / 1024.0,
                   total / 1024.0);
            fflush(stdout);
            last = t; last_total = total;
        }
    }
    double dt = now() - t0;
    printf("server sent %.2f MB in %.2fs = %.2f MB/s (%.1f kbit/s)\n",
           total / 1048576.0, dt, total / 1048576.0 / dt,
           total * 8.0 / dt / 1000.0);
    close(cs);
    close(ls);
    return 0;
}

static int run_client(const char *host, int port, double seconds) {
    int s = socket(AF_INET, SOCK_STREAM, 0);
    if (s < 0) { perror("socket"); return 1; }
    struct sockaddr_in a;
    memset(&a, 0, sizeof(a));
    a.sin_family = AF_INET;
    a.sin_port = htons((uint16_t)port);
    if (inet_pton(AF_INET, host, &a.sin_addr) != 1) {
        fprintf(stderr, "bad address %s\n", host);
        return 1;
    }
    if (connect(s, (struct sockaddr *)&a, sizeof(a)) < 0) { perror("connect"); return 1; }

    int one = 1;
    setsockopt(s, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));

    static unsigned char buf[256 * 1024];
    double t0 = now(), last = t0;
    long long total = 0, last_total = 0;
    while (now() - t0 < seconds) {
        ssize_t n = recv(s, buf, sizeof(buf), 0);
        if (n == 0) break;                 /* clean end of stream */
        if (n < 0) { if (errno == EINTR) continue; break; }
        total += n;
        double t = now();
        if (t - last >= 1.0) {
            printf("  %.1f kB/s (total %.0f kB)\n",
                   (total - last_total) / (t - last) / 1024.0,
                   total / 1024.0);
            fflush(stdout);
            last = t; last_total = total;
        }
    }
    double dt = now() - t0;
    printf("client received %.2f MB in %.2fs = %.2f MB/s (%.1f kbit/s)\n",
           total / 1048576.0, dt, total / 1048576.0 / dt,
           total * 8.0 / dt / 1000.0);
    close(s);
    return 0;
}

int main(int argc, char **argv) {
    if (argc >= 2 && strcmp(argv[1], "-l") == 0) {
        int port = argc > 2 ? atoi(argv[2]) : 5201;
        double secs = argc > 3 ? atof(argv[3]) : 10.0;
        return run_server(port, secs);
    }
    if (argc >= 2 && strcmp(argv[1], "-c") == 0) {
        if (argc < 3) { fprintf(stderr, "usage: mrsperf -c HOST [port] [secs]\n"); return 2; }
        int port = argc > 3 ? atoi(argv[3]) : 5201;
        double secs = argc > 4 ? atof(argv[4]) : 10.0;
        return run_client(argv[2], port, secs);
    }
    fprintf(stderr, "usage: mrsperf -l [port] [secs] | -c HOST [port] [secs]\n");
    return 2;
}
