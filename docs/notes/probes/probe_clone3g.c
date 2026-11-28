// the last orderings: size-vs-EFAULT, the tid-pointer faults, set_tid_size bound,
// and CLONE_CLEAR_SIGHAND's behaviour.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#include <poll.h>
struct clone_args { uint64_t flags,pidfd,child_tid,parent_tid,exit_signal,stack,stack_size,tls,set_tid,set_tid_size,cgroup; };
static int up[2];
static void child_body(void){char c='C';write(up[1],&c,1);syscall(60,0);__builtin_unreachable();}
__attribute__((naked,noinline)) static pid_t tramp(void*a,size_t s){(void)a;(void)s;
 __asm__ __volatile__("movl $435,%eax\n syscall\n testq %rax,%rax\n jne 1f\n xorl %ebp,%ebp\n call child_body\n 1:\n ret\n");}
static void rows(const char*n,struct clone_args*a,size_t sz){
  errno=0; pid_t k=tramp(a,sz);
  char c=0; ssize_t r=-1; if(k>0){struct pollfd pf={up[0],POLLIN,0}; if(poll(&pf,1,200)>0)r=read(up[0],&c,1);}
  printf("%-44s -> %6d errno=%d (%s) ran=%c\n",n,k,errno,strerror(errno),r==1?c:'.');
  if(k>0)waitpid(k,NULL,0x40000000);
}
static void handler(int s){(void)s;}
int main(void){
  pipe(up); size_t ss=1<<20; char*base=mmap(NULL,ss,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS|MAP_STACK,-1,0);
  struct clone_args a;
  // pointer/size order
  errno=0; long r=syscall(435,(void*)0x1,(size_t)8);
  printf("%-44s -> %6ld errno=%d (%s)\n","args=0x1 size=8",r,errno,strerror(errno));
  errno=0; r=syscall(435,(void*)0x1,(size_t)64);
  printf("%-44s -> %6ld errno=%d (%s)\n","args=0x1 size=64",r,errno,strerror(errno));
  errno=0; r=syscall(435,NULL,(size_t)8);
  printf("%-44s -> %6ld errno=%d (%s)\n","args=NULL size=8",r,errno,strerror(errno));

  memset(&a,0,sizeof(a)); a.exit_signal=SIGCHLD; a.stack=(uint64_t)base; a.stack_size=ss;
  a.flags=0x100000ULL; a.parent_tid=1;
  rows("PARENT_SETTID parent_tid=1", &a, sizeof(a));
  memset(&a,0,sizeof(a)); a.exit_signal=SIGCHLD; a.stack=(uint64_t)base; a.stack_size=ss;
  a.flags=0x200000ULL|0x100ULL; a.child_tid=1;
  rows("CLEARTID|VM child_tid=1", &a, sizeof(a));

  // set_tid with a valid two-entry array
  { uint32_t tids[2]={0,0};
    memset(&a,0,sizeof(a)); a.exit_signal=SIGCHLD; a.stack=(uint64_t)base; a.stack_size=ss;
    a.set_tid=(uint64_t)tids; a.set_tid_size=2;
    rows("set_tid size=2 valid ptr", &a, sizeof(a));
    a.set_tid_size=1;
    rows("set_tid size=1 valid ptr", &a, sizeof(a));
  }

  // CLONE_CLEAR_SIGHAND: does a non-default handler in the caller survive in the child?
  signal(SIGUSR1, handler);
  memset(&a,0,sizeof(a)); a.exit_signal=SIGCHLD; a.stack=(uint64_t)base; a.stack_size=ss;
  a.flags=0x100000000ULL; // CLONE_CLEAR_SIGHAND
  rows("CLONE_CLEAR_SIGHAND with SIGUSR1 handler", &a, sizeof(a));
  signal(SIGUSR1, SIG_DFL);
  return 0;
}
