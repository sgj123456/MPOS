/* Does a master write reach the slave's line discipline synchronously? */
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <termios.h>
#include <sys/ioctl.h>
#include <unistd.h>

#ifndef FIONREAD
#define FIONREAD 0x541B
#endif

static int q(int fd){ int v=-7777; if(ioctl(fd,FIONREAD,&v)<0) return -errno; return v; }

int main(void){
    int m=posix_openpt(O_RDWR|O_NOCTTY); grantpt(m); unlockpt(m);
    int sl=open(ptsname(m),O_RDWR|O_NOCTTY);

    struct termios t; tcgetattr(sl,&t); t.c_lflag|=ICANON; tcsetattr(sl,TCSANOW,&t);
    write(m,"hi\n",3);
    printf("immediately after write: slave=%d master=%d\n", q(sl), q(m));
    usleep(30000);
    printf("after 30ms:              slave=%d master=%d\n", q(sl), q(m));

    // raw
    int m2=posix_openpt(O_RDWR|O_NOCTTY); grantpt(m2); unlockpt(m2);
    int sl2=open(ptsname(m2),O_RDWR|O_NOCTTY);
    struct termios t2; tcgetattr(sl2,&t2); t2.c_lflag&=~ICANON; tcsetattr(sl2,TCSANOW,&t2);
    write(m2,"hello",5);
    printf("raw immediately: slave=%d\n", q(sl2));
    usleep(30000);
    printf("raw after 30ms:  slave=%d\n", q(sl2));
    return 0;
}
