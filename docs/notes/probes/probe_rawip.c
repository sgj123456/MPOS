// probe_rawip.c — what Linux answers for socket(AF_INET, SOCK_RAW, IPPROTO_RAW),
// the door busybox's udhcpc opens first (measured on the guest: "udhcpc:
// socket(AF_INET,3,255): Protocol not supported").
//
// The question is not whether the socket opens (it does) but what the kernel
// promises about the caller's own IP header: which fields it fills in, whether a
// destination argument is required or ignored, and whether such a socket receives
// anything at all. Everything here stays on the loopback: the packet is captured
// on `lo` with an AF_PACKET socket and a UDP socket is bound to receive it, so no
// frame reaches a real link.
//
//   cc -O0 -o /tmp/probe_rawip probe_rawip.c
//   sudo /tmp/probe_rawip
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <linux/if_ether.h>
#include <linux/if_packet.h>
#include <net/if.h>
#include <netinet/ip.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static void report(const char *what, long n) {
    if (n < 0)
        printf("  %-34s = -1 (%s)\n", what, strerror(errno));
    else
        printf("  %-34s = %ld\n", what, n);
}

int main(void) {
    int raw = socket(AF_INET, SOCK_RAW, IPPROTO_RAW);
    report("socket(AF_INET,SOCK_RAW,IPPROTO_RAW)", raw);
    if (raw < 0)
        return 1;

    int hdrincl = -1;
    socklen_t hlen = sizeof hdrincl;
    if (getsockopt(raw, IPPROTO_IP, IP_HDRINCL, &hdrincl, &hlen) == 0)
        printf("  %-34s = %d\n", "getsockopt(IP_HDRINCL)", hdrincl);
    else
        report("getsockopt(IP_HDRINCL)", -1);

    // A receiver, so the packet has somewhere to land: UDP on 127.0.0.1:9999.
    int udp = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in mine = {.sin_family = AF_INET};
    mine.sin_port = htons(9999);
    inet_pton(AF_INET, "127.0.0.1", &mine.sin_addr);
    report("bind(udp 127.0.0.1:9999)", bind(udp, (struct sockaddr *)&mine, sizeof mine));

    // A capture on `lo`, so the header the kernel actually sent can be read back.
    int cap = socket(AF_PACKET, SOCK_RAW, htons(ETH_P_ALL));
    struct sockaddr_ll bind_ll = {.sll_family = AF_PACKET};
    bind_ll.sll_protocol = htons(ETH_P_ALL);
    bind_ll.sll_ifindex = if_nametoindex("lo");
    report("bind(packet lo)", bind(cap, (struct sockaddr *)&bind_ll, sizeof bind_ll));

    // A complete IP packet with the caller's own header: version/IHL 0x45, a
    // bogus total length (0) and a zero checksum and source - the three fields
    // Linux is expected to fill in - then UDP and one byte of payload.
    unsigned char pkt[29];
    memset(pkt, 0, sizeof pkt);
    pkt[0] = 0x45;          // version 4, IHL 5
    pkt[8] = 64;            // ttl
    pkt[9] = IPPROTO_UDP;   // protocol
    pkt[16] = 127; pkt[17] = 0; pkt[18] = 0; pkt[19] = 1;  // destination
    pkt[20] = 0x0e; pkt[21] = 0x27;   // source port 3623
    pkt[22] = 0x27; pkt[23] = 0x0f;   // destination port 9999
    pkt[24] = 0x00; pkt[25] = 0x09;   // udp length 9
    pkt[26] = 0; pkt[27] = 0;         // udp checksum (0 = none)
    pkt[28] = 'Z';

    printf("header sent : ");
    for (int i = 0; i < 20; i++) printf("%02x ", pkt[i]);
    printf("\n");

    // (a) no destination at all: does Linux take it from the header?
    report("sendto(len 29, dst NULL)", sendto(raw, pkt, sizeof pkt, 0, NULL, 0));

    // (b) a destination that agrees with the header.
    struct sockaddr_in to = {.sin_family = AF_INET};
    inet_pton(AF_INET, "127.0.0.1", &to.sin_addr);
    report("sendto(len 29, dst 127.0.0.1)",
           sendto(raw, pkt, sizeof pkt, 0, (struct sockaddr *)&to, sizeof to));

    // (c) a header shorter than a header.
    report("sendto(len 3, dst NULL)", sendto(raw, pkt, 3, 0, NULL, 0));
    report("sendto(len 3, dst 127.0.0.1)",
           sendto(raw, pkt, 3, 0, (struct sockaddr *)&to, sizeof to));

    // (c2) a destination that disagrees with the header's: which one wins?
    struct sockaddr_in other = {.sin_family = AF_INET};
    inet_pton(AF_INET, "127.0.0.2", &other.sin_addr);
    report("sendto(dst 127.0.0.2, header .1)",
           sendto(raw, pkt, sizeof pkt, 0, (struct sockaddr *)&other, sizeof other));

    // (c3) a total length in the header that is not the sent length: is it
    // overwritten, or believed?
    unsigned char lying[29];
    memcpy(lying, pkt, sizeof pkt);
    lying[2] = 0x00; lying[3] = 0x05;   // "the packet is 5 bytes"
    report("sendto(header says 5, sent 29)",
           sendto(raw, lying, sizeof lying, 0, (struct sockaddr *)&to, sizeof to));

    // (d) does such a socket receive anything, ever?
    unsigned char back[64];
    report("recv(MSG_DONTWAIT)", recv(raw, back, sizeof back, MSG_DONTWAIT));

    // What arrived, and what the header looked like when it left - every frame,
    // because the interesting cases are the ones where the argument and the
    // header disagree, and one captured frame cannot tell two sends apart.
    unsigned char frame[2048];
    for (int n = 0; n < 4; n++) {
        ssize_t got = recv(cap, frame, sizeof frame, MSG_DONTWAIT);
        if (got < 34)
            break;
        unsigned char *ip = frame + 14;
        printf("captured #%d: total_len=%u id=%02x%02x ttl=%u proto=%u "
               "src=%u.%u.%u.%u dst=%u.%u.%u.%u\n",
               n, (ip[2] << 8) | ip[3], ip[4], ip[5], ip[8], ip[9], ip[12], ip[13],
               ip[14], ip[15], ip[16], ip[17], ip[18], ip[19]);
    }
    unsigned char payload[64];
    printf("udp payload bytes received: %zd\n", recv(udp, payload, sizeof payload, MSG_DONTWAIT));

    // Where the capability is asked, and in what order: Linux gates raw sockets
    // on CAP_NET_RAW, and the question a caller can tell apart is whether an
    // unsupported *protocol* is refused before or after a missing capability.
    if (setuid(1000) == 0) {
        int fd = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
        report("unprivileged SOCK_RAW proto ICMP", fd);
        if (fd >= 0) close(fd);
        fd = socket(AF_INET, SOCK_RAW, IPPROTO_RAW);
        report("unprivileged SOCK_RAW proto RAW", fd);
        if (fd >= 0) close(fd);
        fd = socket(AF_INET, SOCK_RAW, 99);
        report("unprivileged SOCK_RAW proto 99", fd);
        if (fd >= 0) close(fd);
        fd = socket(AF_INET, SOCK_RAW, IPPROTO_TCP);
        report("unprivileged SOCK_RAW proto TCP", fd);
        if (fd >= 0) close(fd);
        fd = socket(AF_PACKET, SOCK_RAW, htons(ETH_P_ALL));
        report("unprivileged AF_PACKET SOCK_RAW", fd);
        if (fd >= 0) close(fd);
        fd = socket(AF_PACKET, SOCK_DGRAM, htons(ETH_P_ALL));
        report("unprivileged AF_PACKET SOCK_DGRAM", fd);
        if (fd >= 0) close(fd);
    } else {
        report("setuid(1000)", -1);
    }
    return 0;
}
