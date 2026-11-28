#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/sem.h>
#include <sys/syscall.h>
#include <unistd.h>
int main(void){
  setvbuf(stdout,NULL,_IONBF,0);
  int id = syscall(SYS_semget, IPC_PRIVATE, 3, 0600);
  printf("id=%d\n", id);
  unsigned char buf[128];
  memset(buf, 0xAA, sizeof buf);
  long r = syscall(SYS_semctl, id, 0, IPC_STAT, (long)buf);
  printf("stat rc=%ld errno=%s\n", r, r==-1?strerrorname_np(errno):"-");
  for (int i=0;i<128;i+=8){
    unsigned long w; memcpy(&w, buf+i, 8);
    printf("%3d: %016lx\n", i, w);
  }
  printf("sizeof(struct semid_ds)=%zu sizeof(struct semid64_ds) unknown\n", sizeof(struct semid_ds));
  return 0;
}
