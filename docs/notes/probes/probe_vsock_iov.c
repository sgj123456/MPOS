#define _GNU_SOURCE
#include <errno.h>
#include <linux/vm_sockets.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>
#define UNMAPPED ((void *)0x1000)
static void row(const char *w, long rc){int e=errno; if(rc>=0) printf("%-50s rc=%ld\n",w,rc); else printf("%-50s rc=%ld errno=%d (%s)\n",w,rc,e,strerror(e));}
int main(void){
  setvbuf(stdout,NULL,_IONBF,0);
  int fd = socket(AF_VSOCK, SOCK_STREAM, 0);
  if (fd < 0) { perror("socket"); return 1; }
  char buf[64];
  struct iovec bad = { .iov_base = UNMAPPED, .iov_len = 12 };
  struct iovec good = { .iov_base = buf, .iov_len = sizeof buf };
  struct msghdr m; memset(&m,0,sizeof m);
  m.msg_iov=&bad; m.msg_iovlen=1;
  row("unconnected recvmsg(iov_base=UNMAPPED)", recvmsg(fd,&m,MSG_DONTWAIT));
  memset(&m,0,sizeof m); m.msg_iov=&good; m.msg_iovlen=1;
  row("unconnected recvmsg(iov_base=good)", recvmsg(fd,&m,MSG_DONTWAIT));
  /* an unmapped msg_name on the same door */
  memset(&m,0,sizeof m); m.msg_iov=&good; m.msg_iovlen=1;
  m.msg_name=UNMAPPED; m.msg_namelen=sizeof(struct sockaddr_vm);
  row("unconnected recvmsg(msg_name=UNMAPPED)", recvmsg(fd,&m,MSG_DONTWAIT));
  /* a listener with a loopback connection, if the host's bus allows one */
  int l = socket(AF_VSOCK, SOCK_STREAM, 0);
  struct sockaddr_vm a; memset(&a,0,sizeof a);
  a.svm_family=AF_VSOCK; a.svm_port=0x4321; a.svm_cid=VMADDR_CID_ANY;
  if (bind(l,(struct sockaddr*)&a,sizeof a)!=0){ perror("bind"); return 0; }
  if (listen(l,1)!=0){ perror("listen"); return 0; }
  socklen_t alen=sizeof a;
  getsockname(l,(struct sockaddr*)&a,&alen);
  printf("listener on cid %u port %u\n", a.svm_cid, a.svm_port);
  for (unsigned cid = 1; cid <= 3; cid++) {
    int c = socket(AF_VSOCK, SOCK_STREAM, 0);
    struct sockaddr_vm p; memset(&p,0,sizeof p);
    p.svm_family=AF_VSOCK; p.svm_port=a.svm_port; p.svm_cid=cid;
    int rc = connect(c,(struct sockaddr*)&p,sizeof p);
    printf("connect(cid=%u) rc=%d errno=%d (%s)\n", cid, rc, rc<0?errno:0, rc<0?strerror(errno):"ok");
    if (rc == 0) {
      int s = accept(l,NULL,NULL);
      printf("  accepted %d\n", s);
      if (s >= 0 && write(s,"twelve bytes",12)==12) {
        memset(&m,0,sizeof m); m.msg_iov=&bad; m.msg_iovlen=1;
        row("  connected recvmsg(iov_base=UNMAPPED)", recvmsg(c,&m,MSG_DONTWAIT));
        memset(&m,0,sizeof m); m.msg_iov=&good; m.msg_iovlen=1;
        long n = recvmsg(c,&m,MSG_DONTWAIT);
        row("  connected recvmsg(good) afterwards", n);
        printf("  the bytes %s\n", n==12?"stayed queued":"were lost");
      }
      if (s>=0) close(s);
      close(c);
      break;
    }
    close(c);
  }
  return 0;
}
