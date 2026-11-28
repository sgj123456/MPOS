// Whose namespace keys an abstract name: the *socket's* or the *caller's*?
//
// Linux gives every `struct sock` its `sk_net`, fixed at creation, so a socket
// carried across an `unshare` should go on answering in the namespace it was
// made in. This probe tells the two candidates apart by making a socket in
// namespace A, leaving for B, and using it there.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#define ABS_BIND "@mpos-where-bind"
#define ABS_DIAL "@mpos-where-dial"

static void addr_of(struct sockaddr_un *sun, const char *name, socklen_t *len) {
    memset(sun, 0, sizeof(*sun));
    sun->sun_family = AF_UNIX;
    sun->sun_path[0] = 0;
    strcpy(sun->sun_path + 1, name + 1);
    *len = offsetof(struct sockaddr_un, sun_path) + 1 + strlen(name + 1);
}

/// A fresh socket in *this* namespace, bound+listening on an abstract name.
static int bind_listen_new(const char *name) {
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un sun;
    socklen_t len;
    addr_of(&sun, name, &len);
    if (bind(fd, (struct sockaddr *)&sun, len) != 0) {
        fprintf(stderr, "bind(%s): %s\n", name, strerror(errno));
        exit(2);
    }
    listen(fd, 4);
    return fd;
}

static void try_connect_new(const char *name, const char *where) {
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un sun;
    socklen_t len;
    addr_of(&sun, name, &len);
    int r = connect(fd, (struct sockaddr *)&sun, len);
    printf("    %s: a socket made here connecting %s -> %s\n", where, name,
           r == 0 ? "OK" : strerror(errno));
    close(fd);
}

int main(void) {
    int ns_a = open("/proc/self/ns/net", O_RDONLY);

    // Leg 1: bind An abstract name using a socket made in A, while standing in B.
    int carried_bind = socket(AF_UNIX, SOCK_STREAM, 0);
    // Leg 2: a socket made in A that will dial a name planted in A.
    int carried_dial = socket(AF_UNIX, SOCK_STREAM, 0);
    printf("A: made two sockets\n");

    int a_listener = bind_listen_new(ABS_DIAL);
    printf("A: a new socket is listening on %s\n", ABS_DIAL);

    if (unshare(CLONE_NEWNET) != 0) {
        perror("unshare");
        return 2;
    }
    printf("B: standing in a second namespace\n");

    struct sockaddr_un sun;
    socklen_t len;
    addr_of(&sun, ABS_BIND, &len);
    int rb = bind(carried_bind, (struct sockaddr *)&sun, len);
    printf("  bind(%s) on a socket made in A, from B -> %s\n", ABS_BIND,
           rb == 0 ? "OK" : strerror(errno));
    if (rb == 0) {
        listen(carried_bind, 4);
    }

    // Whose table did that land in? Ask from B with a socket B made...
    try_connect_new(ABS_BIND, "B");
    // ...and with the other socket A made (whose namespace is A).
    {
        int r = connect(carried_dial, (struct sockaddr *)&sun, len);
        printf("    a socket made in A connecting %s (from B) -> %s\n", ABS_BIND,
               r == 0 ? "OK" : strerror(errno));
    }

    // Now the dial side: a socket made in A dialling a name planted in A.
    addr_of(&sun, ABS_DIAL, &len);
    int carried_dial2 = socket(AF_UNIX, SOCK_STREAM, 0); // made in B, as control
    printf("  control: a socket made in B connecting %s -> ", ABS_DIAL);
    printf("%s\n", connect(carried_dial2, (struct sockaddr *)&sun, len) == 0
                       ? "OK" : strerror(errno));
    {
        int made_in_b = socket(AF_UNIX, SOCK_STREAM, 0);
        (void)made_in_b;
    }

    if (setns(ns_a, CLONE_NEWNET) != 0) {
        perror("setns");
        return 2;
    }
    printf("back in A\n");
    try_connect_new(ABS_BIND, "A (back)");
    (void)a_listener;
    return 0;
}
