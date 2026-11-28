#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
static void o(const char *n, long v){printf("%-56s %ld errno=%d (%s)\n",n,v,errno,strerror(errno));}
int main(void){
    int sv[2]; char b[16]; ssize_t n;
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    int fd=open("/dev/null",O_RDONLY);
    struct iovec iov={.iov_base=(void*)"", .iov_len=0};
    char cb[CMSG_SPACE(sizeof(int))]; memset(cb,0,sizeof cb);
    struct msghdr sm={0}; sm.msg_iov=&iov; sm.msg_iovlen=1;
    sm.msg_control=cb; sm.msg_controllen=sizeof cb;
    struct cmsghdr *cm=CMSG_FIRSTHDR(&sm);
    cm->cmsg_level=SOL_SOCKET; cm->cmsg_type=SCM_RIGHTS; cm->cmsg_len=CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(cm),&fd,sizeof fd);
    errno=0; n=sendmsg(sv[0],&sm,0); o("sendmsg 0 bytes + fd",n);
    errno=0; n=recv(sv[1],b,16,MSG_PEEK|MSG_DONTWAIT); o("recv 16 peek|nowait, 0-byte msg queued",n);
    errno=0; n=recv(sv[1],b,16,MSG_DONTWAIT); o("recv 16 nowait",n);
    errno=0; n=recv(sv[1],b,16,MSG_DONTWAIT); o("recv 16 nowait again",n);
    close(sv[0]); close(sv[1]);
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    fd=open("/dev/null",O_RDONLY);
    memset(cb,0,sizeof cb); memset(&sm,0,sizeof sm);
    sm.msg_iov=&iov; sm.msg_iovlen=1; sm.msg_control=cb; sm.msg_controllen=sizeof cb;
    cm=CMSG_FIRSTHDR(&sm);
    cm->cmsg_level=SOL_SOCKET; cm->cmsg_type=SCM_RIGHTS; cm->cmsg_len=CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(cm),&fd,sizeof fd);
    sendmsg(sv[0],&sm,0);
    struct sockaddr_un src; socklen_t sl=sizeof src;
    errno=0; n=recvfrom(sv[1],b,16,MSG_PEEK|MSG_DONTWAIT,(struct sockaddr*)&src,&sl);
    o("recvfrom peek|nowait, 0-byte msg queued",n);
    errno=0; n=recvfrom(sv[1],b,16,MSG_DONTWAIT,(struct sockaddr*)&src,&sl);
    o("recvfrom nowait",n);
    return 0;
}
