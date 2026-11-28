#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/sem.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#define shmctl_x(id,cmd,buf) syscall(SYS_shmctl,(long)(id),(long)(cmd),(void*)(buf))
#define semctl_x(id,num,cmd,arg) syscall(SYS_semctl,(long)(id),(long)(num),(long)(cmd),(arg))
static void t(const char *w, long r){ printf("%-46s = %ld (%s)\n", w, r, r==-1?strerrorname_np(errno):"ok"); errno=0; }
int main(void){
  setvbuf(stdout,NULL,_IONBF,0);
  int sh = syscall(SYS_shmget, IPC_PRIVATE, 4096, 0600);
  int se = syscall(SYS_semget, 0x6d6d08, 1, IPC_CREAT|0600);
  pid_t c = fork();
  if (c==0){
    setgid(65534); setuid(65534);
    errno=0; t("nobody shm IPC_SET buf=0", shmctl_x(sh, IPC_SET, 0));
    errno=0; t("nobody shm IPC_STAT buf=0", shmctl_x(sh, IPC_STAT, 0));
    errno=0; t("nobody sem IPC_SET arg=0", semctl_x(se, 0, IPC_SET, 0));
    errno=0; t("nobody sem IPC_STAT arg=0", semctl_x(se, 0, IPC_STAT, 0));
    errno=0; t("nobody sem GETVAL", semctl_x(se, 0, GETVAL, 0));
    _exit(0);
  }
  int st; waitpid(c,&st,0);
  semctl_x(se,0,IPC_RMID,0);
  return 0;
}
