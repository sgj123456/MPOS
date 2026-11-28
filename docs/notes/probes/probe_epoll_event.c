#include <stddef.h>
#include <stdio.h>
#include <sys/epoll.h>
int main(void) {
    printf("sizeof=%zu data=%zu\n", sizeof(struct epoll_event),
           offsetof(struct epoll_event, data));
    return 0;
}
