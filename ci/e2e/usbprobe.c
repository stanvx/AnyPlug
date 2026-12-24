/*
 * usbprobe - moves bytes between a USB gadget function and the device node
 * that the imported (USB/IP) copy of that gadget produced, and compares them.
 *
 *   usbprobe hid-in   HIDG HIDRAW COUNT          input reports, gadget -> host
 *   usbprobe hid-out  HIDG HIDRAW COUNT          output reports, host -> gadget
 *   usbprobe hid-key  HIDG EVENT                 a key press arrives via evdev
 *   usbprobe latency  HIDG HIDRAW COUNT LABEL    prints two JSON lines
 *   usbprobe poweroff                            ends the VM
 *   usbprobe tty      TXDEV RXDEV BYTES          serial data, one direction
 *
 * Every wait has a deadline. Exit status 0 only if every byte matched.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <poll.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/reboot.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#define IO_TIMEOUT_MS 5000
#define IN_REPORT_LEN 8

static void die(const char *fmt, ...)
{
	va_list ap;

	fprintf(stderr, "usbprobe: ");
	va_start(ap, fmt);
	vfprintf(stderr, fmt, ap);
	va_end(ap);
	fputc('\n', stderr);
	exit(1);
}

static uint64_t now_us(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000000u + (uint64_t)ts.tv_nsec / 1000u;
}

static int open_dev(const char *path)
{
	int fd = open(path, O_RDWR | O_NONBLOCK | O_NOCTTY);

	if (fd < 0)
		die("open %s: %s", path, strerror(errno));
	return fd;
}

static void wait_ready(int fd, short events, const char *what)
{
	struct pollfd p = { .fd = fd, .events = events };
	int r;

	do {
		r = poll(&p, 1, IO_TIMEOUT_MS);
	} while (r < 0 && errno == EINTR);
	if (r < 0)
		die("%s: poll: %s", what, strerror(errno));
	if (r == 0)
		die("%s: timed out after %d ms", what, IO_TIMEOUT_MS);
	if (!(p.revents & events))
		die("%s: device went away (revents 0x%x)", what, p.revents);
}

static void send_report(int fd, const uint8_t *buf, size_t len, const char *what)
{
	ssize_t n;

	for (;;) {
		wait_ready(fd, POLLOUT, what);
		n = write(fd, buf, len);
		if (n == (ssize_t)len)
			return;
		if (n < 0 && (errno == EAGAIN || errno == EINTR))
			continue;
		die("%s: write returned %zd: %s", what, n, n < 0 ? strerror(errno) : "short write");
	}
}

/* hidraw has no write queue and reports no useful POLLOUT, so write directly. */
static void send_hidraw(int fd, const uint8_t *buf, size_t len, const char *what)
{
	ssize_t n = write(fd, buf, len);

	if (n != (ssize_t)len)
		die("%s: write returned %zd: %s", what, n, n < 0 ? strerror(errno) : "short write");
}

static size_t recv_report(int fd, uint8_t *buf, size_t cap, const char *what)
{
	ssize_t n;

	for (;;) {
		wait_ready(fd, POLLIN, what);
		n = read(fd, buf, cap);
		if (n > 0)
			return (size_t)n;
		if (n < 0 && (errno == EAGAIN || errno == EINTR))
			continue;
		die("%s: read returned %zd: %s", what, n, n < 0 ? strerror(errno) : "end of file");
	}
}

/* Drop whatever enumeration left behind (LED reports, a stale key report). */
static void drain(int fd)
{
	struct pollfd p = { .fd = fd, .events = POLLIN };
	uint8_t junk[256];

	while (poll(&p, 1, 200) > 0 && (p.revents & POLLIN))
		if (read(fd, junk, sizeof(junk)) <= 0)
			break;
}

static void expect(const uint8_t *want, size_t want_len, const uint8_t *got, size_t got_len,
		   const char *what, long index)
{
	size_t i;

	if (want_len == got_len && memcmp(want, got, want_len) == 0)
		return;
	fprintf(stderr, "usbprobe: %s #%ld mismatch\n  sent    ", what, index);
	for (i = 0; i < want_len; i++)
		fprintf(stderr, " %02x", want[i]);
	fprintf(stderr, "\n  received");
	for (i = 0; i < got_len; i++)
		fprintf(stderr, " %02x", got[i]);
	fputc('\n', stderr);
	exit(1);
}

/* A keyboard report of six letter keys that differs from its neighbours. */
static void make_input(uint8_t *r, long i)
{
	int k;

	memset(r, 0, IN_REPORT_LEN);
	for (k = 0; k < 6; k++)
		r[2 + k] = (uint8_t)(0x04 + (i * 7 + i / 26 + k * 4) % 26);
}

static void hid_in(int hidg, int hidraw, long count)
{
	uint8_t want[IN_REPORT_LEN], got[64];
	size_t n;
	long i;

	drain(hidraw);
	for (i = 0; i < count; i++) {
		make_input(want, i);
		send_report(hidg, want, sizeof(want), "gadget input report");
		n = recv_report(hidraw, got, sizeof(got), "imported hidraw");
		expect(want, sizeof(want), got, n, "input report", i);
	}
	printf("hid-in: %ld reports, all bytes match\n", count);
}

static void hid_out(int hidg, int hidraw, long count)
{
	uint8_t want, frame[2], got[64];
	size_t n;
	long i;

	drain(hidg);
	for (i = 0; i < count; i++) {
		want = (uint8_t)(1 + i % 31); /* five keyboard LEDs, never zero */
		frame[0] = 0;                 /* no report ID */
		frame[1] = want;
		send_hidraw(hidraw, frame, sizeof(frame), "imported hidraw output");
		n = recv_report(hidg, got, sizeof(got), "gadget output report");
		expect(&want, 1, got, n, "output report", i);
	}
	printf("hid-out: %ld reports, all bytes match\n", count);
}

static void wait_key(int ev, int code, int value)
{
	struct input_event e;
	uint64_t deadline = now_us() + IO_TIMEOUT_MS * 1000ull;

	while (now_us() < deadline) {
		if (recv_report(ev, (uint8_t *)&e, sizeof(e), "imported evdev") != sizeof(e))
			die("short evdev read");
		if (e.type == EV_KEY && e.code == code && e.value == value)
			return;
	}
	die("evdev never reported key %d value %d", code, value);
}

static void hid_key(int hidg, int ev)
{
	uint8_t press[IN_REPORT_LEN] = { 0, 0, 0x04 }, release[IN_REPORT_LEN] = { 0 };

	/* An earlier report may have left the A key down. */
	send_report(hidg, release, sizeof(release), "gadget key release");
	send_report(hidg, press, sizeof(press), "gadget key press");
	wait_key(ev, KEY_A, 1);
	send_report(hidg, release, sizeof(release), "gadget key release");
	wait_key(ev, KEY_A, 0);
	printf("hid-key: KEY_A press and release seen on evdev\n");
}

static int cmp_u64(const void *a, const void *b)
{
	uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;

	return (x > y) - (x < y);
}

static uint64_t percentile(const uint64_t *sorted, long n, int pct)
{
	long rank = (n * pct + 99) / 100; /* nearest rank */

	return sorted[rank > 0 ? rank - 1 : 0];
}

static void print_latency(const char *label, const char *kind, uint64_t *us, long n)
{
	uint64_t sum = 0;
	long i;

	for (i = 0; i < n; i++)
		sum += us[i];
	qsort(us, (size_t)n, sizeof(*us), cmp_u64);
	printf("{\"path\":\"%s\",\"kind\":\"%s\",\"count\":%ld,\"min_us\":%llu,\"mean_us\":%llu,"
	       "\"p50_us\":%llu,\"p95_us\":%llu,\"p99_us\":%llu,\"max_us\":%llu}\n",
	       label, kind, n, (unsigned long long)us[0], (unsigned long long)(sum / (uint64_t)n),
	       (unsigned long long)percentile(us, n, 50), (unsigned long long)percentile(us, n, 95),
	       (unsigned long long)percentile(us, n, 99), (unsigned long long)us[n - 1]);
}

/*
 * input:     gadget writes a report, the imported hidraw delivers it.
 * roundtrip: the host writes an output report, the gadget answers with an
 *            input report, the host receives it.
 */
static void latency(int hidg, int hidraw, long count, const char *label)
{
	uint64_t *in = calloc((size_t)count, sizeof(*in)), *rt = calloc((size_t)count, sizeof(*rt));
	uint8_t want[IN_REPORT_LEN], got[64], led, frame[2] = { 0, 0 };
	uint64_t t0;
	size_t n;
	long i;

	if (!in || !rt)
		die("out of memory");
	srand(1);
	drain(hidraw);
	drain(hidg);
	for (i = 0; i < count; i++) {
		/* Do not run in lockstep with the endpoint polling interval. */
		usleep((useconds_t)(rand() % 3000));
		make_input(want, i);
		t0 = now_us();
		send_report(hidg, want, sizeof(want), "gadget input report");
		n = recv_report(hidraw, got, sizeof(got), "imported hidraw");
		in[i] = now_us() - t0;
		expect(want, sizeof(want), got, n, "input report", i);
	}
	for (i = 0; i < count; i++) {
		usleep((useconds_t)(rand() % 3000));
		led = (uint8_t)(1 + i % 31);
		frame[1] = led;
		make_input(want, i + 1);
		t0 = now_us();
		send_hidraw(hidraw, frame, sizeof(frame), "imported hidraw output");
		n = recv_report(hidg, got, sizeof(got), "gadget output report");
		expect(&led, 1, got, n, "output report", i);
		send_report(hidg, want, sizeof(want), "gadget input report");
		n = recv_report(hidraw, got, sizeof(got), "imported hidraw");
		rt[i] = now_us() - t0;
		expect(want, sizeof(want), got, n, "input report", i);
	}
	print_latency(label, "input", in, count);
	print_latency(label, "roundtrip", rt, count);
	free(in);
	free(rt);
}

static void make_raw(int fd, const char *path)
{
	struct termios t;

	if (tcgetattr(fd, &t) != 0)
		die("tcgetattr %s: %s", path, strerror(errno));
	cfmakeraw(&t);
	t.c_cflag |= CLOCAL | CREAD;
	if (tcsetattr(fd, TCSANOW, &t) != 0)
		die("tcsetattr %s: %s", path, strerror(errno));
	tcflush(fd, TCIOFLUSH);
}

/* All 256 byte values occur, and a lost or repeated block cannot go unseen. */
static uint8_t pattern(size_t i)
{
	return (uint8_t)(i * 31 + (i >> 8) * 17 + (i >> 16));
}

static void tty_copy(const char *tx_path, const char *rx_path, size_t total)
{
	int tx = open_dev(tx_path), rx = open_dev(rx_path);
	uint8_t buf[512];
	size_t sent = 0, received = 0, len, i;
	ssize_t n;

	make_raw(tx, tx_path);
	make_raw(rx, rx_path);
	usleep(200000); /* line coding and DTR reach the gadget */
	drain(rx);

	while (received < total) {
		struct pollfd p[2] = {
			{ .fd = rx, .events = POLLIN },
			{ .fd = tx, .events = (short)(sent < total ? POLLOUT : 0) },
		};

		if (poll(p, 2, IO_TIMEOUT_MS) <= 0)
			die("tty stalled: sent %zu, received %zu of %zu", sent, received, total);
		if (p[0].revents & POLLIN) {
			n = read(rx, buf, sizeof(buf));
			if (n < 0 && errno != EAGAIN)
				die("read %s: %s", rx_path, strerror(errno));
			for (i = 0; n > 0 && i < (size_t)n; i++, received++)
				if (received >= total || buf[i] != pattern(received))
					die("tty byte %zu is %02x, expected %02x", received,
					    buf[i], pattern(received));
		} else if (p[0].revents) {
			die("%s went away after %zu bytes", rx_path, received);
		}
		if (p[1].revents & POLLOUT) {
			len = total - sent < sizeof(buf) ? total - sent : sizeof(buf);
			for (i = 0; i < len; i++)
				buf[i] = pattern(sent + i);
			n = write(tx, buf, len);
			if (n < 0 && errno != EAGAIN)
				die("write %s: %s", tx_path, strerror(errno));
			if (n > 0)
				sent += (size_t)n;
		} else if (p[1].revents) {
			die("%s went away after %zu bytes", tx_path, sent);
		}
	}
	printf("tty: %zu bytes %s -> %s, all match\n", total, tx_path, rx_path);
	close(tx);
	close(rx);
}

static long parse_count(const char *s)
{
	long n = strtol(s, NULL, 10);

	if (n <= 0)
		die("bad count: %s", s);
	return n;
}

int main(int argc, char **argv)
{
	const char *cmd = argc > 1 ? argv[1] : "";

	if (!strcmp(cmd, "hid-in") && argc == 5)
		hid_in(open_dev(argv[2]), open_dev(argv[3]), parse_count(argv[4]));
	else if (!strcmp(cmd, "hid-out") && argc == 5)
		hid_out(open_dev(argv[2]), open_dev(argv[3]), parse_count(argv[4]));
	else if (!strcmp(cmd, "hid-key") && argc == 4)
		hid_key(open_dev(argv[2]), open_dev(argv[3]));
	else if (!strcmp(cmd, "latency") && argc == 6)
		latency(open_dev(argv[2]), open_dev(argv[3]), parse_count(argv[4]), argv[5]);
	else if (!strcmp(cmd, "tty") && argc == 5)
		tty_copy(argv[2], argv[3], (size_t)parse_count(argv[4]));
	else if (!strcmp(cmd, "poweroff") && getpid() != 1 && getppid() == 1)
		return reboot(RB_POWER_OFF) ? 1 : 0;
	else
		die("usage: see the comment at the top of usbprobe.c");
	return 0;
}
