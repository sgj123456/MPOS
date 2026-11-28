#define _GNU_SOURCE
#include <errno.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
struct ipc64_perm_x { int key; unsigned uid,gid,cuid,cgid,mode; unsigned short seq,pad2; unsigned long u1,u2; };
struct shmid64_ds { struct ipc64_perm_x p; size_t segsz; long atime,dtime,ctime; int cpid,lpid; unsigned long nattch,u4,u5; };
#define shmctl(id,cmd,buf) syscall(SYS_shmctl,(long)(id),(long)(cmd),(void*)(buf))
static void try(const char *what, long rc){ printf("  %-40s rc=%ld errno=%s\n", what, rc, rc==-1?strerrorname_np(errno):"-"); }
int main(void){
    key_t k = 0x777701;
    int id = shmget(k, 4096, IPC_CREAT|0600);
    printf("root id=%d key=%x sizeof ds=%zu\n", id, k, sizeof(struct shmid64_ds));
    pid_t c = fork();
    if (c==0){
        setgid(65534); setuid(65534);
        errno=0; try("shmget(key,0,0)", shmget(k,0,0));
        errno=0; try("shmget(key,4096,0)", shmget(k,4096,0));
        errno=0; try("shmget(key,4096,0400)", shmget(k,4096,0400));
        errno=0; try("shmget(key,4096,0600)", shmget(k,4096,0600));
        errno=0; try("shmget(key,0,IPC_CREAT)", shmget(k,0,IPC_CREAT));
        errno=0; try("shmget(key,0,IPC_CREAT|0600)", shmget(k,0,IPC_CREAT|0600));
        errno=0; try("shmget(key,8192,0)", shmget(k,8192,0));
        errno=0; try("shmget(key,4096,IPC_EXCL)", shmget(k,4096,IPC_EXCL));
        errno=0; try("shmget(key,4096,IPC_CREAT|IPC_EXCL)", shmget(k,4096,IPC_CREAT|IPC_EXCL));
        errno=0; try("shmat(id,0,0)", (long)shmat(id,NULL,0));
        errno=0; try("shmat(id,0,SHM_RDONLY)", (long)shmat(id,NULL,SHM_RDONLY));
        errno=0; try("shmctl(id,IPC_STAT)", shmctl(id,IPC_STAT,&(struct shmid64_ds){0}));
        errno=0; try("shmctl(id,IPC_SET)", shmctl(id,IPC_SET,&(struct shmid64_ds){0}));
        errno=0; try("shmctl(id,IPC_RMID)", shmctl(id,IPC_RMID,NULL));
        fflush(stdout); _exit(0);
    }
    int st; waitpid(c,&st,0);
    /* world-readable segment */
    int ro = shmget(0x777702, 4096, IPC_CREAT|0644);
    c = fork();
    if (c==0){
        setgid(65534); setuid(65534);
        errno=0; try("0644: shmget(key,0,0)", shmget(0x777702,0,0));
        errno=0; try("0644: shmat(0)", (long)shmat(ro,NULL,0));
        errno=0; try("0644: shmat(RDONLY)", (long)shmat(ro,NULL,SHM_RDONLY));
        errno=0; try("0644: shmctl IPC_STAT", shmctl(ro,IPC_STAT,&(struct shmid64_ds){0}));
        fflush(stdout); _exit(0);
    }
    waitpid(c,&st,0);
    /* SHM_REMAP over a live mapping */
    int rm = shmget(IPC_PRIVATE, 4096, 0600);
    void *at = shmat(rm, (void*)0x730000000000UL, 0);
    void *at2 = shmat(rm, (void*)0x730000000000UL, SHM_REMAP);
    printf("SHM_REMAP over own mapping: first=%p second=%p\n", at, at2);
    /* count attaches of read-only mapping */
    struct shmid64_ds d; memset(&d,0,sizeof d);
    shmctl(rm, IPC_STAT, &d); printf("nattch after 2 attaches (one remap)=%lu\n", d.nattch);
    /* exhaustion of SHMMNI */
    int made=0, last=0;
    for (int i=0;i<5000;i++){ int x=shmget(IPC_PRIVATE,1,0600); if(x<0){last=i;break;} made++; if(!(i%1000)) printf("  created %d\n", made); }
    printf("SHMMNI exhaustion after %d, errno=%s\n", made, strerrorname_np(errno));
    return 0;
}
