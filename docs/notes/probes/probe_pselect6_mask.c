#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
static volatile sig_atomic_t ran=0;
static void h(int s){ sigset_t cur; sigprocmask(SIG_SETMASK,NULL,&cur); ran=1; fprintf(stderr,"handler sig=%d blocked=%d\n",s,sigismember(&cur,SIGUSR1)); }
struct psig { const sigset_t *ss; unsigned long ss_len; };
int main(void){
 sigset_t block, wait; sigemptyset(&block); sigaddset(&block,SIGUSR1); sigprocmask(SIG_BLOCK,&block,NULL);
 struct sigaction sa; memset(&sa,0,sizeof sa); sa.sa_handler=h; sigaction(SIGUSR1,&sa,NULL);
 pid_t pid=fork(); if(pid==0){ usleep(100000); kill(getppid(),SIGUSR1); _exit(0); }
 sigemptyset(&wait); struct psig ps={ &wait, 8 }; struct { long s,n; } ts={1,0};
 errno=0; long r=syscall(SYS_pselect6,0,0,0,0,&ts,&ps); int e=errno;
 sigset_t cur; sigprocmask(SIG_SETMASK,NULL,&cur);
 printf("pselect6 r=%ld errno=%d ran=%d blocked_after=%d\n",r,e,ran,sigismember(&cur,SIGUSR1));
 waitpid(pid,NULL,0); return 0;
}
