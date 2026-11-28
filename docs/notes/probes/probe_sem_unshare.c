#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/sem.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
struct sembuf_x { unsigned short sem_num; short sem_op; short sem_flg; };
#define semget_x(k,n,f) syscall(SYS_semget,(long)(k),(long)(n),(long)(f))
#define semop_x(id,o,n) syscall(SYS_semop,(long)(id),(void*)(o),(long)(n))
#define semctl_x(id,num,cmd,arg) syscall(SYS_semctl,(long)(id),(long)(num),(long)(cmd),(arg))
int main(void){
  setvbuf(stdout,NULL,_IONBF,0);
  int k = 0x6d6d07;
  int s = semget_x(k, 1, IPC_CREAT|0600);
  semctl_x(s,0,SETVAL,0);
  pid_t c = fork();
  if (c==0){
    struct sembuf_x up = {0,1,SEM_UNDO};
    long r = semop_x(s,&up,1);
    printf(" child semop(+1,UNDO) = %ld val=%ld\n", r, semctl_x(s,0,GETVAL,0));
    r = syscall(SYS_unshare, CLONE_SYSVSEM);
    printf(" child unshare(CLONE_SYSVSEM) = %ld (%s)\n", r, r==-1?strerrorname_np(errno):"ok");
    _exit(0);
  }
  int st; waitpid(c,&st,0);
  printf("after child exit with unshare: val=%ld\n", semctl_x(s,0,GETVAL,0));
  /* control: a child that does not unshare */
  semctl_x(s,0,SETVAL,0);
  c = fork();
  if (c==0){ struct sembuf_x up = {0,1,SEM_UNDO}; semop_x(s,&up,1); _exit(0); }
  waitpid(c,&st,0);
  printf("after child exit without unshare: val=%ld\n", semctl_x(s,0,GETVAL,0));
  semctl_x(s,0,IPC_RMID,0);
  return 0;
}
