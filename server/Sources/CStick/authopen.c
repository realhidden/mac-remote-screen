#include "cstick.h"
#include <fcntl.h>
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

int mrs_authopen(const char *path) {
    int s[2], fd = -1, status = 0;
    char flags[16];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, s)) return -1;
    fcntl(s[0], F_SETFD, FD_CLOEXEC);
    snprintf(flags, sizeof flags, "%d", O_RDWR);
    char *argv[] = { "authopen", "-stdoutpipe", "-o", flags, (char *)path, NULL };
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_adddup2(&fa, s[1], 1);
    posix_spawn_file_actions_addclose(&fa, s[1]);
    pid_t pid;
    int rc = posix_spawn(&pid, "/usr/libexec/authopen", &fa, NULL, argv, environ);
    posix_spawn_file_actions_destroy(&fa);
    close(s[1]);
    if (rc) { close(s[0]); return -1; }

    char byte, ctl[CMSG_SPACE(sizeof(int))];
    struct iovec io = { &byte, 1 };
    struct msghdr m = { .msg_iov = &io, .msg_iovlen = 1, .msg_control = ctl, .msg_controllen = sizeof ctl };
    if (recvmsg(s[0], &m, 0) >= 0) {
        struct cmsghdr *c = CMSG_FIRSTHDR(&m);
        if (c && c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS) memcpy(&fd, CMSG_DATA(c), sizeof fd);
    }
    close(s[0]);
    waitpid(pid, &status, 0);
    return fd;
}
