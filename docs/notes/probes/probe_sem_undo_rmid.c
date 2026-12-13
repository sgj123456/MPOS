/*
 * What happens to a process's SEM_UNDO adjustment when the set is removed?
 *
 * The question this probe answers: does Linux keep the undo structure (and its
 * semadj array) after IPC_RMID, or does freeary detach and free it? The
 * user-visible window is SEM_INFO's `semusz` field, which Linux re-purposes as
 * "undo structures in use" - so read it before the set exists, while a process
 * holds an adjustment, after the set is removed, and after a few
 * create/record/remove rounds.
 *
 * Measured on Linux 7.3.6-arch1-2, 2026-12-14:
 *
 *   start:           semusz=0 semaem=0
 *   after undo:      semusz=1 semaem=0   (one undo structure, two semadj slots)
 *   after rmid:      semusz=0 semaem=0   (the structure went with the set)
 *   after 3 rounds:  semusz=0 semaem=0   (64 slots each, removed each round)
 *
 * The first two readings say the count is per (process, set) pair, not per
 * semaphore; the third says IPC_RMID is a reclamation door, not just a number
 * that stops resolving. This is the shape MPOS's undo list was missing: its
 * records outlived the set until the task exited, so a create/record/remove
 * loop grew the list without bound.
 *
 * Build: cc -O0 -o probe_sem_undo_rmid probe_sem_undo_rmid.c
 * Run:   ./probe_sem_undo_rmid
 */

#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/sem.h>

union semun {
    int val;
    struct semid_ds *buf;
    unsigned short *array;
};

static void sem_info(const char *tag)
{
    struct seminfo si;
    memset(&si, 0, sizeof si);
    errno = 0;
    int rc = semctl(0, 0, SEM_INFO, &si);
    printf("%-16s rc=%d semusz=%d semaem=%d semmni=%d semmns=%d semume=%d errno=%d\n",
           tag, rc, si.semusz, si.semaem, si.semmni, si.semmns, si.semume, errno);
}

int main(void)
{
    sem_info("start");

    int id = semget(IPC_PRIVATE, 4, 0600 | IPC_CREAT);
    printf("semget=%d errno=%d\n", id, errno);

    struct sembuf ops[2] = {
        { .sem_num = 0, .sem_op = 1, .sem_flg = SEM_UNDO },
        { .sem_num = 1, .sem_op = 1, .sem_flg = SEM_UNDO },
    };
    errno = 0;
    int rc = semop(id, ops, 2);
    printf("semop=%d errno=%d\n", rc, errno);
    sem_info("after undo");

    errno = 0;
    rc = semctl(id, 0, IPC_RMID);
    printf("rmid=%d errno=%d\n", rc, errno);
    sem_info("after rmid");

    /* The loop the MPOS bug was: a fresh set, an undo record on every slot,
     * then the set removed. If the records outlive the sets, semusz climbs. */
    for (int round = 0; round < 3; round++) {
        int fresh = semget(IPC_PRIVATE, 64, 0600 | IPC_CREAT);
        if (fresh < 0) {
            printf("round %d semget errno=%d\n", round, errno);
            break;
        }
        struct sembuf many[64];
        for (int i = 0; i < 64; i++) {
            many[i].sem_num = i;
            many[i].sem_op = 1;
            many[i].sem_flg = SEM_UNDO;
        }
        if (semop(fresh, many, 64) != 0)
            printf("round %d semop errno=%d\n", round, errno);
        if (semctl(fresh, 0, IPC_RMID) != 0)
            printf("round %d rmid errno=%d\n", round, errno);
    }
    sem_info("after 3 rounds");
    return 0;
}
