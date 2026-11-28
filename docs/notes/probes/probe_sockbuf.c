/* What Linux does with `SO_SNDBUF`/`SO_RCVBUF`, number by number.
 *
 * The question this answers is the one ROADMAP carries as "TCP's record-only
 * buffer sizes": this kernel stores memory-size values unchanged and reports
 * them back, while Linux *doubles* what the caller asks for, clamps it at a
 * family floor and at the sysctl ceiling, and refuses a negative amount. And
 * the two places the number governs on Linux are the ones this probe measures:
 * how many datagrams a full send buffer admits before a non-blocking sender
 * hears EAGAIN, and the point at which a datagram is "too big" (which is the
 * protocol's 65507 and not the buffer at all).
 *
 * Shape A is the previous probe's: an on-link neighbour that never answers
 * ARP, so the sent skbs keep their send-buffer charge and the queue fills.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static void sysctl(const char *path)
{
	char buf[64] = {0};
	FILE *f = fopen(path, "r");
	if (!f) {
		printf("%s: unreadable\n", path);
		return;
	}
	if (!fgets(buf, sizeof buf, f))
		buf[0] = 0;
	fclose(f);
	printf("%s = %s", path, buf);
}

static int get(int fd, int opt)
{
	int v = -12345;
	socklen_t sl = sizeof v;
	if (getsockopt(fd, SOL_SOCKET, opt, &v, &sl) < 0)
		return -errno;
	return v;
}

/* Set one option to `want`, then report the syscall's own answer and what a
 * read-back says. */
static void set_and_read(int fd, const char *what, int opt, int want)
{
	int rc, got;
	errno = 0;
	rc = setsockopt(fd, SOL_SOCKET, opt, &want, sizeof want);
	int e = errno;
	got = get(fd, opt);
	if (rc == 0)
		printf("  %-9s ask %-10d -> rc 0, reads back %d\n", what, want, got);
	else
		printf("  %-9s ask %-10d -> rc -1 errno %s (%d), still %d\n", what,
		       want, strerror(e), e, got);
}

static const int wants[] = { 0, 1, 100, 2048, 2304, 4608, 10000, 100000,
			     10000000, -1 };

static void table(int type, const char *name)
{
	int fd = socket(AF_INET, type, 0);
	if (fd < 0) {
		printf("%s: socket failed\n", name);
		return;
	}
	printf("\n== %s fresh socket ==\n", name);
	printf("  SO_SNDBUF reads %d, SO_RCVBUF reads %d\n", get(fd, SO_SNDBUF),
	       get(fd, SO_RCVBUF));
	for (unsigned i = 0; i < sizeof wants / sizeof wants[0]; i++)
		set_and_read(fd, "SNDBUF", SO_SNDBUF, wants[i]);
	for (unsigned i = 0; i < sizeof wants / sizeof wants[0]; i++)
		set_and_read(fd, "RCVBUF", SO_RCVBUF, wants[i]);
	close(fd);
}

/* Shape A: fill the send buffer behind an unresolved neighbour and count what
 * goes in before a non-blocking sender is refused. */
static int burst(int fd, size_t len, const struct sockaddr_in *to)
{
	static char buf[70000];
	memset(buf, 0x5a, sizeof buf);
	int sent = 0;
	for (int i = 0; i < 4096; i++) {
		ssize_t n = sendto(fd, buf, len, 0, (const struct sockaddr *)to,
				   sizeof(*to));
		if (n < 0)
			return sent;
		sent++;
	}
	return sent;
}

static void queue_depth(void)
{
	struct sockaddr_in dead = {
		.sin_family = AF_INET,
		.sin_port = htons(9),
		.sin_addr.s_addr = htonl(0xac1c2df9), /* 172.28.45.249 */
	};
	static const int asks[] = { 0, 1, 4608, 10000, 65536, 200000 };
	printf("\n== how many 1400-byte datagrams the send buffer admits ==\n");
	for (unsigned i = 0; i < sizeof asks / sizeof asks[0]; i++) {
		int fd = socket(AF_INET, SOCK_DGRAM, 0);
		int got;
		fcntl(fd, F_SETFL, O_NONBLOCK);
		int want = asks[i];
		setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &want, sizeof want);
		got = get(fd, SO_SNDBUF);
		int n = burst(fd, 1400, &dead);
		printf("  ask %-7d -> reads %-8d accepted %d\n", want, got, n);
		close(fd);
	}
}

static void datagram_lines(void)
{
	struct sockaddr_in lo = {
		.sin_family = AF_INET,
		.sin_port = htons(9),
		.sin_addr.s_addr = htonl(INADDR_LOOPBACK),
	};
	static char big[70000];
	memset(big, 0x5a, sizeof big);
	printf("\n== the datagram line, and whether the buffer is it ==\n");
	int fd = socket(AF_INET, SOCK_DGRAM, 0);
	int floor = 1, got;
	setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &floor, sizeof floor);
	got = get(fd, SO_SNDBUF);
	printf("  a socket with SO_SNDBUF at its floor reads %d\n", got);
	static const size_t sizes[] = { 1400, 5600, 65507, 65508 };
	for (unsigned i = 0; i < sizeof sizes / sizeof sizes[0]; i++) {
		errno = 0;
		ssize_t n = sendto(fd, big, sizes[i], 0, (struct sockaddr *)&lo,
				   sizeof lo);
		printf("  %zu-byte datagram: ret %zd errno %d %s\n", sizes[i], n,
		       n < 0 ? errno : 0, n < 0 ? strerror(errno) : "ok");
	}
	close(fd);
}

int main(void)
{
	sysctl("/proc/sys/net/core/wmem_max");
	sysctl("/proc/sys/net/core/rmem_max");
	sysctl("/proc/sys/net/core/wmem_default");
	sysctl("/proc/sys/net/core/rmem_default");
	table(SOCK_DGRAM, "SOCK_DGRAM");
	table(SOCK_STREAM, "SOCK_STREAM");
	queue_depth();
	datagram_lines();
	return 0;
}
