#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <sys/wait.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <time.h>
#include <limits.h>
#define FUTEX_WAIT_PRIVATE 128
#define FUTEX_WAKE_PRIVATE 129
static uint64_t ns(void){ struct timespec t; clock_gettime(CLOCK_MONOTONIC,&t); return (uint64_t)t.tv_sec*1000000000ull+t.tv_nsec; }
static int seq; static uint64_t t0, lat[200]; static int pipefd[2]; static int maxr=0;
static int cmpu(const void *a,const void *b){ uint64_t x=*(const uint64_t*)a,y=*(const uint64_t*)b; return x<y?-1:x>y; }
static void *waiter(void *arg){
    for(int i=0;i<200;i++){
        int want=2*i;
        while(__atomic_load_n(&seq,__ATOMIC_ACQUIRE)!=2*i+1){
            int v=__atomic_load_n(&seq,__ATOMIC_ACQUIRE);
            if(v==want) syscall(SYS_futex,&seq,FUTEX_WAIT_PRIVATE,want,NULL,NULL,0);
        }
        lat[i]=ns()-t0;
        __atomic_store_n(&seq,2*i+2,__ATOMIC_RELEASE);
    }
    return NULL;
}
static void *pwaiter(void *arg){
    for(int i=0;i<200;i++){
        struct pollfd p={.fd=pipefd[0],.events=POLLIN};
        poll(&p,1,-1);
        lat[i]=ns()-t0;
        char c; read(pipefd[0],&c,1);
        __atomic_store_n(&seq,2*i+2,__ATOMIC_RELEASE);
    }
    return NULL;
}
static void run_child(const char *path, char *const argv[]){
    struct rusage ru; struct timespec a,b;
    pid_t p=fork();
    if(p==0){ int dn=open("/dev/null",O_WRONLY); dup2(dn,1); dup2(dn,2); execv(path,argv); _exit(127); }
    clock_gettime(CLOCK_MONOTONIC,&a);
    int st; wait4(p,&st,0,&ru);
    clock_gettime(CLOCK_MONOTONIC,&b);
    uint64_t wall=(uint64_t)(b.tv_sec-a.tv_sec)*1000000000ull+(b.tv_nsec-a.tv_nsec);
    const char *nm=path+strlen(path); for(const char*c=path;c<path+strlen(path);c++) if(*c=='/') nm=c+1;
    printf("%-8s wall=%7.2f ms user=%6.2f ms sys=%6.2f ms minflt=%6ld majflt=%ld maxrss=%ld KB\n",
        nm, wall/1e6,(ru.ru_utime.tv_sec*1e6+ru.ru_utime.tv_usec)/1e3,
        (ru.ru_stime.tv_sec*1e6+ru.ru_stime.tv_usec)/1e3,ru.ru_minflt,ru.ru_majflt,ru.ru_maxrss);
}
int main(){
    char *rt[]={"rustc","--version",NULL}; char *tr[]={"/bin/true",NULL};
    run_child("/bin/true",tr);
    run_child("/root/.rustup/toolchains/stable-x86_64-unknown-linux-musl/bin/rustc",rt);
    run_child("/root/.cargo/bin/rustc",rt);
    __atomic_store_n(&seq,0,__ATOMIC_RELEASE);
    pthread_t th; pthread_create(&th,NULL,waiter,NULL);
    for(int i=0;i<200;i++){
        while(__atomic_load_n(&seq,__ATOMIC_ACQUIRE)!=2*i) {}
        t0=ns(); __atomic_store_n(&seq,2*i+1,__ATOMIC_RELEASE); syscall(SYS_futex,&seq,FUTEX_WAKE_PRIVATE,1,NULL,NULL,0);
    }
    pthread_join(th,NULL);
    qsort(lat,200,sizeof(uint64_t),cmpu);
    printf("futex wake->wait p50=%lu ns p99=%lu ns\n",lat[100],lat[198]);
    pipe(pipefd); __atomic_store_n(&seq,0,__ATOMIC_RELEASE);
    pthread_create(&th,NULL,pwaiter,NULL);
    for(int i=0;i<200;i++){
        while(__atomic_load_n(&seq,__ATOMIC_ACQUIRE)!=2*i) {}
        t0=ns(); write(pipefd[1],"x",1);
    }
    pthread_join(th,NULL);
    qsort(lat,200,sizeof(uint64_t),cmpu);
    printf("pipe poll p50=%lu ns p99=%lu ns\n",lat[100],lat[198]);
    uint64_t s=ns(); for(int i=0;i<100000;i++) syscall(SYS_getpid);
    uint64_t e=ns(); printf("getpid %.0f ns/call\n",(double)(e-s)/100000);
    s=ns(); for(int i=0;i<100000;i++) syscall(SYS_futex,&seq,FUTEX_WAKE_PRIVATE,1,NULL,NULL,0);
    e=ns(); printf("futex wake(no waiter) %.0f ns/call\n",(double)(e-s)/100000);
    return 0;
}
