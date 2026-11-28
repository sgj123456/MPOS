#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <stddef.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/syscall.h>
#include <unistd.h>
struct ipc64_perm_x { int key; unsigned uid,gid,cuid,cgid,mode; unsigned short seq,pad2; unsigned long u1,u2; };
struct shmid64_ds { struct ipc64_perm_x p; size_t segsz; long atime,dtime,ctime; int cpid,lpid; unsigned long nattch,u4,u5; };
#define shmctl(id,cmd,buf) syscall(SYS_shmctl,(long)(id),(long)(cmd),(void*)(buf))
int main(void){
  int a = shmget(IPC_PRIVATE, 4096, 0600);
  struct shmid64_ds d; memset(&d,0,sizeof d); shmctl(a,IPC_STAT,&d);
  printf("a=%d seq=%u\n", a, d.p.seq);
  shmctl(a, IPC_RMID, NULL);
  int b = shmget(IPC_PRIVATE, 4096, 0600);
  memset(&d,0,sizeof d); shmctl(b,IPC_STAT,&d);
  printf("after rmid b=%d seq=%u (delta=%d)\n", b, d.p.seq, b-a);
  /* repeatedly rmid and re-create the same slot */
  for (int i=0;i<3;i++){ int x=shmget(IPC_PRIVATE,4096,0600); memset(&d,0,sizeof d); shmctl(x,IPC_STAT,&d); printf(" new x=%d seq=%u\n", x, d.p.seq); shmctl(x,IPC_RMID,NULL);}
  /* stale id after reuse */
  int s = shmget(IPC_PRIVATE, 4096, 0600);
  memset(&d,0,sizeof d); shmctl(s,IPC_STAT,&d);
  printf("s=%d seq=%u\n", s, d.p.seq);
  return 0;
}
