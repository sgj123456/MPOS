/*
 * probe_aarch64_rndr.c - which ID register carries FEAT_RNDR, and whether the
 * instruction really draws, measured on the host's QEMU before this kernel's
 * present path was trusted.
 *
 * Build: LDLLD=$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld/ld.lld
 *        clang --target=aarch64-none-elf -O2 -nostdlib -ffreestanding \
 *            -fno-stack-protector --ld-path=$LDLLD \
 *            -Wl,-Ttext=0x40080000 -Wl,-e,_start \
 *            -o probe-rndr.elf probe_aarch64_rndr.c
 * Run:   timeout 10 qemu-system-aarch64 -machine virt -cpu max -accel tcg \
 *            -m 256 -nographic -kernel probe-rndr.elf
 *        (repeat with -cpu cortex-a57 and the other models named above; the
 *        program prints PROBE_DONE and parks, so the timeout is how it ends)
 *
 * The kernel reads `ID_AA64ISAR0_EL1` bits [63:60] and calls the feature
 * FEAT_RNDR. Measured on QEMU 11.1.4, 2026-12-12: the field *is* ISAR0's, and
 * 0b0001 is FEAT_RNG (Arm's official name; RNDR/RNDRRS are the instructions).
 * `cortex-a57`, `a53`, `a55`, `a72`, `a76`, `a710` and `neoverse-n1` read
 * 0; `neoverse-n2`, `neoverse-v1` and `max` read 1, and on all three `RNDR`
 * and `RNDRRS` returned fresh on the first try in 8 of 8 draws (this program
 * prints both ID registers so a reader of the *wrong* one is visible: on
 * `neoverse-n2`, ISAR2's [63:60] is 0 while ISAR0's is 1, so an ISAR2 reader
 * would report absent on a core that draws - the counterfactual for the
 * kernel's register choice).
 */
typedef unsigned long u64;

#define UART 0x09000000UL
#define UART_DR (*(volatile unsigned int *)(UART + 0x00))
#define UART_FR (*(volatile unsigned int *)(UART + 0x18))
#define UART_CR (*(volatile unsigned int *)(UART + 0x30))

static void putc_(char c)
{
	while (UART_FR & (1u << 5))
		;
	UART_DR = (unsigned char)c;
}

static void puts_(const char *s)
{
	while (*s)
		putc_(*s++);
}

static void puthex(u64 v)
{
	puts_("0x");
	for (int shift = 60; shift >= 0; shift -= 4)
		putc_("0123456789abcdef"[(v >> shift) & 0xf]);
}

static u64 isar0(void)
{
	u64 v;
	__asm__ volatile("mrs %0, id_aa64isar0_el1" : "=r"(v));
	return v;
}

static u64 isar2(void)
{
	u64 v;
	__asm__ volatile("mrs %0, id_aa64isar2_el1" : "=r"(v));
	return v;
}

struct draw {
	u64 value;
	u64 fresh; /* NZCV taken from the instruction: Z clear means fresh. */
};

static struct draw rndr(void)
{
	struct draw d;
	__asm__ volatile("mrs %0, s3_3_c2_c4_0\n\tcset %1, ne"
			 : "=r"(d.value), "=r"(d.fresh));
	return d;
}

static struct draw rndrs(void)
{
	struct draw d;
	__asm__ volatile("mrs %0, s3_3_c2_c4_1\n\tcset %1, ne"
			 : "=r"(d.value), "=r"(d.fresh));
	return d;
}

char stack[4096] __attribute__((aligned(16)));

/* The entry is assembly because QEMU hands over with SP invalid: a C prologue
 * would push before the first instruction that could give it a stack. */
__asm__(".global _start\n"
	"_start:\n"
	"  adrp x9, stack\n"
	"  add x9, x9, :lo12:stack\n"
	"  add x9, x9, #4096\n"
	"  mov sp, x9\n"
	"  b probe_main\n");

void probe_main(void);
void probe_main(void)
{
	/* QEMU's PL011 model only emits while UARTEN and TXE are set. */
	UART_CR = (1u << 0) | (1u << 8) | (1u << 9);

	u64 i0 = isar0(), i2 = isar2();
	puts_("ID_AA64ISAR0_EL1 ");
	puthex(i0);
	puts_(" field63:60 ");
	puthex((i0 >> 60) & 0xf);
	puts_("\nID_AA64ISAR2_EL1 ");
	puthex(i2);
	puts_(" field63:60 ");
	puthex((i2 >> 60) & 0xf);
	puts_("\n");

	for (int i = 0; i < 8; i++) {
		struct draw a = rndr(), b = rndrs();
		puts_("RNDR ");
		puthex(a.value);
		puts_(a.fresh ? " fresh" : " stale");
		puts_("  RNDRRS ");
		puthex(b.value);
		puts_(b.fresh ? " fresh" : " stale");
		putc_('\n');
	}

	puts_("PROBE_DONE\n");
	for (;;)
		__asm__ volatile("wfi");
}