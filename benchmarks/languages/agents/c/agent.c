// The sandbox agent in C with mbedTLS. Behaviour: ../../SPEC.md
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#include "mbedtls/memory_buffer_alloc.h"
#include "mbedtls/ssl.h"
#include "mbedtls/x509_crt.h"
#include "psa/crypto.h"
#include "ca.h" // unsigned char builtin_ca[], zero-terminated PEM

#ifdef __aarch64__
#define ARCH "arm64"
#else
#define ARCH "amd64"
#endif
enum { KEPT = 20, FRAG = 4096 };
typedef unsigned long long u64;

static char host[256], port[8], addr[80], token[256], id[256], parent[256];
static long every, backoff_max;
static double began;
static volatile sig_atomic_t stopping;

static double now_ms(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
#define say(...) dprintf(2, "watchfor-sandbox: " __VA_ARGS__)
static void die(const char *s) { say("%s\n", s); exit(2); }
static void on_term(int s) { (void)s; stopping = 1; }

psa_status_t mbedtls_psa_external_get_random(mbedtls_psa_external_random_context_t *c, uint8_t *out, size_t n, size_t *got) {
	(void)c;
	for (*got = 0; *got < n;) {
		ssize_t k = getrandom(out + *got, n - *got, 0);
		if (k < 0 && errno != EINTR) return PSA_ERROR_INSUFFICIENT_ENTROPY;
		if (k > 0) *got += k;
	}
	return PSA_SUCCESS;
}
static unsigned char pool[256 << 10]; // all memory of mbedTLS; only touched pages count. the malloc of zig cc 0.17 grows with every connection
static int tls_random(void *c, unsigned char *out, size_t n) { size_t g; return mbedtls_psa_external_get_random(c, out, n, &g) ? -1 : 0; }
static void random_id(char *out) {
	unsigned char b[8]; size_t n;
	if (mbedtls_psa_external_get_random(0, b, sizeof b, &n)) die("no random numbers");
	for (int i = 0; i < 8; i++) sprintf(out + 2 * i, "%02x", b[i]);
}
static char ok_char(char c) { return c < 0x20 || c > 0x7e || c == '"' || c == '\\' ? '_' : c; }

// ---- settings ----------------------------------------------------------------

static void setting(const char *k, char *out, size_t cap) {
	const char *v = getenv(k); if (!v) return;
	if (strlen(v) >= cap) die("host, token and id: 1 to 255 characters");
	strcpy(out, v);
}
static long env_ms(const char *k, long d) { const char *v = getenv(k); long n = v ? atol(v) : 0; return n > 0 ? n : d; }
static void settings(void) {
	const char *u = getenv("WATCHFOR_URL"); if (!u || !*u) u = "https://ingest.lab";
	if (strncmp(u, "https://", 8)) die("WATCHFOR_URL must start with https://");
	u += 8; size_t n = strcspn(u, ":/");
	if (n == 0 || n > 255) die("host, token and id: 1 to 255 characters");
	memcpy(host, u, n); snprintf(port, sizeof port, "%d", u[n] == ':' ? atoi(u + n + 1) : 443);
	setting("WATCHFOR_TOKEN", token, sizeof token); setting("WATCHFOR_ID", id, sizeof id); setting("WATCHFOR_ADDR", addr, sizeof addr);
	if (strpbrk(token, "\r\n")) die("host, token and id: 1 to 255 characters");
	for (char *p = id; *p; p++) *p = ok_char(*p);
	if (!*id) random_id(id);
	every = env_ms("WATCHFOR_EVERY_MS", 15000); backoff_max = env_ms("WATCHFOR_BACKOFF_MAX_MS", 60000);
}

// ---- collecting ----------------------------------------------------------------

static char buf[65536]; // the file read last
static char kept[KEPT][FRAG]; static int len[KEPT], nkept; // a ring would save copies that almost never happen
static char *frag; static int n; static long stamp;
struct proc { int pid; u64 cpu; };
static struct proc *procs, *procs2; static size_t nprocs, cap1, cap2;
static u64 pcpu[8], pused, pthr, prx, ptx; static double at; static int have, restores;
static const char *cg;

static char *rd(const char *p, int once) {
	int f = open(p, O_RDONLY | O_CLOEXEC); size_t k = 0; ssize_t r; buf[0] = 0;
	if (f < 0) return buf;
	while (k < sizeof buf - 1 && (r = read(f, buf + k, sizeof buf - 1 - k)) > 0) { k += r; if (once) break; }
	close(f); buf[k] = 0; return buf;
}
static char *rcg(const char *name) { char p[128]; snprintf(p, sizeof p, "%s/%s", cg, name); return rd(p, 0); }
static u64 num(const char *s) { while (*s == ' ' || *s == '\t' || *s == ':') s++; return *s >= '0' && *s <= '9' ? strtoull(s, 0, 10) : 0; }
static u64 field(const char *s, const char *key) { // the number after key at the start of a line
	size_t k = strlen(key);
	while (s && *s) { if (!strncmp(s, key, k)) return num(s + k); s = strchr(s, '\n'); if (s) s++; }
	return 0;
}
static const char *nth(const char *s, int k) { // from the kth blank-separated word on
	for (;; k--) { // by hand: strspn and strcspn of zig cc 0.17 measure the whole rest of the string at every call
		while (*s == ' ' || *s == '\t') s++;
		if (!k || !*s) return s;
		while (*s && *s != ' ' && *s != '\t' && *s != '\n') s++;
		if (*s == '\n') return "";
	}
}
static u64 since(u64 now, u64 *prev) { u64 d = now < *prev ? 0 : now - *prev; *prev = now; return d; }

static void add(const char *name, double v, const char *label) {
	long long m = v * 1000; char num[32], l[96] = "";
	int k = snprintf(num, sizeof num, "%lld.%03lld", m / 1000, m % 1000);
	while (num[k - 1] == '0') num[--k] = 0;
	if (num[k - 1] == '.') num[--k] = 0;
	if (label && *label) { char c[65]; int i = 0; for (; label[i] && i < 64; i++) c[i] = ok_char(label[i]); c[i] = 0; snprintf(l, sizeof l, ",\"l\":{\"name\":\"%s\"}", c); }
	k = snprintf(frag + n, FRAG - n, "%s{\"t\":%ld,\"m\":\"%s\",\"v\":%s%s}", n ? "," : "", stamp, name, num, l);
	if (k < FRAG - n) n += k; else frag[n] = 0;
}

static int under(const char *p, const char *dir) { size_t k = strlen(dir); return !strncmp(p, dir, k) && (p[k] == ' ' || p[k] == '/'); }
static void disk(void) {
	static const char *no[] = {"/proc", "/sys", "/dev", "/run", "/etc"}, *net[] = {"nfs", "cifs", "smb", "fuse", "9p", "ceph"};
	char best[256] = ""; u64 size = 0; int root = 0; struct statfs f; char *m = rd("/proc/self/mounts", 0);
	for (int pass = 0; pass < 2 && !root; pass++)
		for (char *s = m, *e; s && *s; s = e ? e + 1 : 0) {
			e = strchr(s, '\n'); const char *p = nth(s, 1), *typ = nth(s, 2); int rw = !strncmp(nth(s, 3), "rw", 2), skip = 0; size_t k = strcspn(p, " \n");
			if (k == 1) { if (pass == 0) root = rw; continue; }
			if (pass == 0 || !rw || k >= sizeof best) continue;
			for (int i = 0; i < 5; i++) skip |= under(p, no[i]);
			for (int i = 0; i < 6; i++) skip |= !strncmp(typ, net[i], strlen(net[i]));
			char q[256]; memcpy(q, p, k); q[k] = 0;
			if (!skip && !statfs(q, &f) && (u64)f.f_blocks * f.f_bsize > size) { size = (u64)f.f_blocks * f.f_bsize; strcpy(best, q); }
		}
	if (root) strcpy(best, "/");
	if (!*best || statfs(best, &f) || !f.f_blocks) return;
	double u = f.f_blocks - f.f_bfree, all = u + f.f_bavail;
	add("disk.used_pct", 100 * u / (all < 1 ? 1 : all), best);
	if (f.f_files) add("disk.inodes_used_pct", 100.0 * (f.f_files - f.f_ffree) / f.f_files, best);
}

static void processes(double dt) {
	DIR *d = opendir("/proc"); struct dirent *e; if (!d) return;
	size_t k = 0, i = 0; int count = 0, zombies = 0; u64 rss, cpu, big = 0, top = 0; char bigname[65] = "", topname[65] = "";
	while ((e = readdir(d))) {
		if (e->d_name[0] < '1' || e->d_name[0] > '9') continue;
		char p[300]; snprintf(p, sizeof p, "/proc/%s/stat", e->d_name);
		char *s = rd(p, 1), *a = strchr(s, '('), *b = strrchr(s, ')'); if (!a || !b || b < a || !b[1] || !b[2]) continue;
		*b = 0; a++; const char *t = nth(b + 2, 11); int pid = atoi(e->d_name);
		count++; zombies += b[2] == 'Z'; cpu = num(t) + num(nth(t, 1)); rss = num(nth(t, 10));
		if (rss > big) { big = rss; snprintf(bigname, sizeof bigname, "%s", a); }
		while (i < nprocs && procs[i].pid < pid) i++; // both lists are sorted: procfs lists by pid
		if (i < nprocs && procs[i].pid == pid && cpu > procs[i].cpu && cpu - procs[i].cpu > top) { top = cpu - procs[i].cpu; snprintf(topname, sizeof topname, "%s", a); }
		if (k == cap2) { size_t c = cap2 ? cap2 * 2 : 128; void *q = realloc(procs2, c * sizeof *procs2); if (!q) continue; procs2 = q; cap2 = c; }
		procs2[k++] = (struct proc){pid, cpu};
	}
	closedir(d);
	struct proc *q = procs; procs = procs2; procs2 = q; size_t c = cap1; cap1 = cap2; cap2 = c; nprocs = k;
	add("proc.count", count, 0); add("proc.zombies", zombies, 0); add("proc.top_rss_bytes", (double)big * sysconf(_SC_PAGESIZE), bigname);
	if (have) add("proc.top_cpu_pct", top / dt, topname);
}

static void sample(void) {
	if (nkept == KEPT) { memmove(kept, kept[1], sizeof kept - FRAG); memmove(len, len + 1, sizeof len - sizeof *len); nkept--; }
	frag = kept[nkept]; n = 0; stamp = time(0);
	double now = now_ms(), dt = (now - at) / 1e3; at = now; if (dt <= 0) have = 0;

	char *s = rd("/proc/stat", 0); double total = 0, busy = 0, steal = 0, cores = 0;
	for (int i = 0; i < 8; i++) { double d = since(num(nth(s, i + 1)), &pcpu[i]); total += d; if (i != 3 && i != 4) busy += d; if (i == 7) steal = d; }
	while ((s = strstr(s, "\ncpu"))) { cores++; s++; }
	if (!cg) {
		if (have && total > 0) { add("cpu.usage_pct", 100 * busy / total, 0); add("cpu.steal_pct", 100 * steal / total, 0); }
	} else {
		s = rcg("cpu.max"); if (*s && *s != 'm') { u64 per = num(nth(s, 1)); cores = (double)num(s) / (per ? per : 1); }
		s = rcg("cpu.stat"); double u = since(field(s, "usage_usec"), &pused), t = since(field(s, "throttled_usec"), &pthr);
		if (have && cores > 0) { add("cpu.usage_pct", u / 1e4 / dt / cores, 0); add("cpu.throttled_pct", t / 1e4 / dt, 0); }
	}
	add("cpu.cores", cores, 0);

	s = rd("/proc/meminfo", 0); u64 limit = field(s, "MemTotal") * 1024, avail = field(s, "MemAvailable") * 1024, used = limit > avail ? limit - avail : 0, oom;
	if (cg) {
		u64 v = num(rcg("memory.max"));
		if (v && v < limit) { limit = v; used = num(rcg("memory.current")); u64 f = field(rcg("memory.stat"), "inactive_file"); used -= f < used ? f : used; }
		oom = field(rcg("memory.events"), "oom_kill ");
	} else oom = field(rd("/proc/vmstat", 0), "oom_kill ");
	add("mem.total_bytes", limit, 0); add("mem.used_bytes", used, 0); add("mem.used_pct", 100.0 * used / (limit ? limit : 1), 0); add("mem.oom_kills", oom, 0);
	static const char *res[] = {"cpu", "memory", "io"};
	for (int i = 0; i < 3; i++) {
		char p[64], m[64]; snprintf(p, sizeof p, cg ? "%s.pressure" : "/proc/pressure/%s", res[i]); s = strstr(cg ? rcg(p) : rd(p, 0), "avg10=");
		snprintf(m, sizeof m, "psi.%s_some_pct", res[i]); if (s) { s += 6; char *dot = strchr(s, '.'); add(m, num(s) + (dot ? num(dot + 1) / 100.0 : 0), 0); }
	}
	disk();

	u64 rx = 0, tx = 0;
	for (s = rd("/proc/net/dev", 0); s && *s; s = strchr(s, '\n'), s = s ? s + 1 : 0) {
		char *e = strchr(s, '\n'), *c = strchr(s, ':'); if (!c || (e && c > e)) continue;
		if (!strncmp(s + strspn(s, " "), "lo:", 3)) continue;
		rx += num(c + 1); tx += num(nth(c + 1, 8));
	}
	double drx = since(rx, &prx), dtx = since(tx, &ptx);
	if (have) { add("net.rx_bytes_per_s", drx / dt, 0); add("net.tx_bytes_per_s", dtx / dt, 0); }
	processes(dt);
	add("sys.uptime_s", num(rd("/proc/uptime", 0)), 0); add("vm.restores", restores, 0);
	have = 1; len[nkept++] = n;
}

// ---- sending -------------------------------------------------------------------

static mbedtls_ssl_config conf; static mbedtls_x509_crt roots; static mbedtls_ssl_context ssl;
static int fd = -1, used_before, accepted; static double deadline, retry_at; static long backoff; // retry_at > 0: a push failed
static char req[KEPT * FRAG + 2048], in[8192], why_not[96]; static int reqlen, bodyat;

static int fail(const char *what, int code) { snprintf(why_not, sizeof why_not, code ? "%s -0x%04x" : "%s", what, (unsigned)-code); return -1; }
static int wait_io(int f, int ev) { // 1: ready, 0: the time is over
	for (;;) { double left = deadline - now_ms(); if (left <= 0) return 0; struct pollfd p = {f, ev, 0}; int r = poll(&p, 1, (int)left + 1); if (r > 0) return 1; if (r < 0 && errno != EINTR) return 0; }
}
static int io_send(void *c, const unsigned char *b, size_t k) { (void)c;
	for (;;) { ssize_t r = send(fd, b, k, MSG_NOSIGNAL); if (r >= 0) return r; if (errno == EINTR) continue; if (errno != EAGAIN) return -1; if (!wait_io(fd, POLLOUT)) return MBEDTLS_ERR_SSL_TIMEOUT; }
}
static int io_recv(void *c, unsigned char *b, size_t k) { (void)c;
	if (now_ms() >= deadline) return MBEDTLS_ERR_SSL_TIMEOUT; // a server that never stops talking
	for (;;) { ssize_t r = recv(fd, b, k, 0); if (r >= 0) return r; if (errno == EINTR) continue; if (errno != EAGAIN) return -1; if (!wait_io(fd, POLLIN)) return MBEDTLS_ERR_SSL_TIMEOUT; }
}
static void drop(void) { if (fd >= 0) { close(fd); fd = -1; mbedtls_ssl_free(&ssl); } }
static void bye(void) { if (fd >= 0) { deadline = now_ms() + 1000; mbedtls_ssl_close_notify(&ssl); drop(); } }

static int dial(void) {
	char h[256], *p = port; snprintf(h, sizeof h, "%s", host);
	if (*addr) { snprintf(h, sizeof h, "%s", addr); p = strrchr(h, ':'); if (!p) return fail("bad WATCHFOR_ADDR", 0); *p++ = 0; }
	struct addrinfo hint = {.ai_socktype = SOCK_STREAM, .ai_flags = AI_NUMERICSERV}, *a, *l; int r = getaddrinfo(h, p, &hint, &l);
	if (r) return fail(gai_strerror(r), 0);
	fail("connect", 0); deadline = now_ms() + (deadline < 0 ? -deadline : 5000);
	for (a = l; a; a = a->ai_next) {
		fd = socket(a->ai_family, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0); if (fd < 0) continue;
		int e = 0, one = 1; socklen_t el = sizeof e; setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
		if (!connect(fd, a->ai_addr, a->ai_addrlen) || (errno == EINPROGRESS && wait_io(fd, POLLOUT) && !getsockopt(fd, SOL_SOCKET, SO_ERROR, &e, &el) && !e)) break;
		snprintf(why_not, sizeof why_not, "connect: %s", e ? strerror(e) : strerror(errno)); close(fd); fd = -1;
	}
	freeaddrinfo(l); if (fd < 0) return -1;
	mbedtls_ssl_init(&ssl); used_before = 0;
	if ((r = mbedtls_ssl_setup(&ssl, &conf)) || (r = mbedtls_ssl_set_hostname(&ssl, host))) return fail("TLS setup", r);
	mbedtls_ssl_set_bio(&ssl, 0, io_send, io_recv, 0);
	while ((r = mbedtls_ssl_handshake(&ssl))) if (r != MBEDTLS_ERR_SSL_WANT_READ && r != MBEDTLS_ERR_SSL_WANT_WRITE) {
		uint32_t f = mbedtls_ssl_get_verify_result(&ssl);
		if (r == MBEDTLS_ERR_X509_CERT_VERIFY_FAILED) return fail("certificate refused, flags", -(int)f);
		return fail("TLS handshake", r);
	}
	return 0;
}

static int tls_read(char *b, int k) {
	for (;;) {
		int r = mbedtls_ssl_read(&ssl, (unsigned char *)b, k);
		if (r > 0) return r;
		if (r != MBEDTLS_ERR_SSL_WANT_READ && r != MBEDTLS_ERR_SSL_WANT_WRITE && r != MBEDTLS_ERR_SSL_RECEIVED_NEW_SESSION_TICKET) return r ? fail("read", r) : fail("connection closed", 0);
	}
}

static int exchange(long limit) { // the status, or -1
	deadline = -(double)limit; // dial() starts the clock after the name lookup
	if (fd < 0) { if (dial()) return -1; } else deadline = now_ms() + limit;
	for (int k = 0, r; k < reqlen; k += r) if ((r = mbedtls_ssl_write(&ssl, (unsigned char *)req + k, reqlen - k)) < 0) { if (r == MBEDTLS_ERR_SSL_WANT_READ || r == MBEDTLS_ERR_SSL_WANT_WRITE) r = 0; else return fail("write", r); }
	int k = 0, r; char *end = 0;
	while (!end) {
		if (k == sizeof in - 1) return fail("answer too long", 0);
		if ((r = tls_read(in + k, sizeof in - 1 - k)) < 0) return -1;
		k += r; in[k] = 0; end = memmem(in, k, "\r\n\r\n", 4);
	}
	#define DIGIT(c) ((c) >= '0' && (c) <= '9')
	if (end - in < 12 || memcmp(in, "HTTP/1.", 7) || in[8] != ' ' || !DIGIT(in[9]) || !DIGIT(in[10]) || !DIGIT(in[11]) || in[9] == '0' || (in[12] != ' ' && in[12] != '\r')) return fail("not HTTP", 0);
	int code = atoi(in + 9), closing = 0; long left = -1; end[2] = 0;
	for (char *l = strstr(in, "\r\n"); l && l[2]; l = strstr(l + 2, "\r\n")) {
		char *h = l + 2;
		if (!strncasecmp(h, "content-length:", 15)) {
			char *v = h + 15 + strspn(h + 15, " \t"), *e; if (!DIGIT(*v)) return fail("bad Content-Length", 0);
			errno = 0; left = strtol(v, &e, 10); e += strspn(e, " \t"); if (errno || *e != '\r' || left > 65536) return fail("bad Content-Length", 0);
		}
		if (!strncasecmp(h, "transfer-encoding:", 18)) closing = 1;
		if (!strncasecmp(h, "connection:", 11) && !strncasecmp(h + 11 + strspn(h + 11, " \t"), "close", 5)) closing = 1;
	}
	if (left >= 0 && !closing) for (left -= k - (end + 4 - in); left > 0; left -= r) if ((r = tls_read(in, left < (long)sizeof in ? left : (long)sizeof in)) < 0) return -1;
	used_before = 1; if (left || closing) bye();
	return code;
}

static void request(const char *why) {
	int body = 0, k; char head[1200];
	k = snprintf(head, sizeof head, "{\"v\":1,\"agent\":\"lab-c\",\"host\":{\"id\":\"%s\",\"name\":\"sandbox-%s\",\"tags\":{\"kind\":\"sandbox\"%s%s%s%s%s%s},\"arch\":\"" ARCH "\"},\"samples\":[", id, id,
		*parent ? ",\"restored_from\":\"" : "", parent, *parent ? "\"" : "", *why ? ",\"why\":\"" : "", why, *why ? "\"" : "");
	for (int i = 0; i < nkept; i++) body += len[i] + 1;
	reqlen = bodyat = snprintf(req, sizeof req, "POST /v1/agent/metrics HTTP/1.1\r\nHost: %s\r\nAuthorization: Bearer %s\r\nContent-Type: application/json\r\nUser-Agent: watchfor-sandbox/c\r\nContent-Length: %d\r\n\r\n", host, token, k + body - 1 + 2);
	memcpy(req + reqlen, head, k); reqlen += k;
	for (int i = 0; i < nkept; i++) { if (i) req[reqlen++] = ','; memcpy(req + reqlen, kept[i], len[i]); reqlen += len[i]; }
	req[reqlen++] = ']'; req[reqlen++] = '}';
}

static int push(const char *why, long limit) {
	if (!nkept) { retry_at = 0; return 0; }
	request(why); int again = fd >= 0 && used_before && strcmp(why, "end"), code = exchange(limit);
	if (code < 0) { drop(); if (again && (code = exchange(limit)) < 0) drop(); }
	if (code / 100 == 2) {
		nkept = 0; backoff = 0; retry_at = 0;
		if (!accepted) { accepted = 1; say("batch accepted %.2f ms after the start\n", now_ms() - began); }
		return 1;
	}
	if (code > 0) { drop(); snprintf(why_not, sizeof why_not, "answered %d", code); if (code == 400 || code == 413 || code == 422) nkept = 0; }
	say("not sent: %s\n", why_not);
	unsigned char r; size_t g; mbedtls_psa_external_get_random(0, &r, 1, &g);
	backoff = backoff ? backoff * 2 : 1000; if (backoff > backoff_max) backoff = backoff_max;
	retry_at = now_ms() + backoff * 0.8 + backoff * 0.4 * r / 255;
	return 0;
}

static void tls_setup(void) {
	static const int suites[] = {MBEDTLS_TLS1_3_AES_128_GCM_SHA256, MBEDTLS_TLS1_3_CHACHA20_POLY1305_SHA256, MBEDTLS_TLS1_3_AES_256_GCM_SHA384, 0};
	static const uint16_t groups[] = {MBEDTLS_SSL_IANA_TLS_GROUP_X25519, MBEDTLS_SSL_IANA_TLS_GROUP_SECP256R1, MBEDTLS_SSL_IANA_TLS_GROUP_NONE};
	const char *ca = getenv("WATCHFOR_CA"); int r;
	mbedtls_x509_crt_init(&roots); mbedtls_ssl_config_init(&conf);
	mbedtls_memory_buffer_alloc_init(pool, sizeof pool);
	if (psa_crypto_init()) die("crypto did not start");
	if (ca && *ca) { char *s = rd(ca, 0); r = mbedtls_x509_crt_parse(&roots, (unsigned char *)s, strlen(s) + 1); }
	else r = mbedtls_x509_crt_parse(&roots, builtin_ca, sizeof builtin_ca);
	if (r) die("no CA certificate");
	if (mbedtls_ssl_config_defaults(&conf, MBEDTLS_SSL_IS_CLIENT, MBEDTLS_SSL_TRANSPORT_STREAM, MBEDTLS_SSL_PRESET_DEFAULT)) die("TLS did not start");
	mbedtls_ssl_conf_rng(&conf, tls_random, 0);
	mbedtls_ssl_conf_authmode(&conf, MBEDTLS_SSL_VERIFY_REQUIRED); mbedtls_ssl_conf_ca_chain(&conf, &roots, 0);
	mbedtls_ssl_conf_min_tls_version(&conf, MBEDTLS_SSL_VERSION_TLS1_3); mbedtls_ssl_conf_ciphersuites(&conf, suites); mbedtls_ssl_conf_groups(&conf, groups);
}

// ---- life ----------------------------------------------------------------------

static volatile unsigned char *page; static u64 seen; static int vmfd = -1;
static u64 generation(void) { u64 a, b; memcpy(&a, (void *)(page + 104), 8); memcpy(&b, (void *)(page + 16), 8); return a + b; }

int main(void) {
	began = now_ms();
	struct sched_param sp = {0}; if (syscall(SYS_sched_setscheduler, 0, SCHED_IDLE, &sp)) setpriority(PRIO_PROCESS, 0, 19);
	settings(); signal(SIGPIPE, SIG_IGN);
	sigset_t block, before; sigemptyset(&block); sigaddset(&block, SIGTERM); sigaddset(&block, SIGINT); sigprocmask(SIG_BLOCK, &block, &before);
	sigdelset(&before, SIGTERM); sigdelset(&before, SIGINT);
	struct sigaction sa = {.sa_handler = on_term}; sigaction(SIGTERM, &sa, 0); sigaction(SIGINT, &sa, 0);
	if (!access("/sys/fs/cgroup/memory.max", F_OK)) cg = "/sys/fs/cgroup";
	const char *check = getenv("WATCHFOR_CHECK");
	if (check && !strcmp(check, "1")) {
		sample(); nkept = 0; sleep(1); sample(); request("check");
		(void)!write(1, req + bodyat, reqlen - bodyat); (void)!write(1, "\n", 1); tls_setup();
		if (!push("check", 5000)) return 1;
		bye(); return 0;
	}
	sample(); tls_setup(); push("start", 5000);
	if ((vmfd = open("/dev/vmclock0", O_RDONLY | O_CLOEXEC)) >= 0) {
		page = mmap(0, sysconf(_SC_PAGESIZE), PROT_READ, MAP_SHARED, vmfd, 0);
		if (page == MAP_FAILED) page = 0; else seen = generation();
	}
	double tick = began + 1000; int polls = page != 0;
	for (;;) {
		double t = now_ms(), next = retry_at > 0 && retry_at < tick ? retry_at : tick; if (next < t) next = t;
		struct timespec ts = {(next - t) / 1e3, (long)((next - t) * 1e6) % 1000000000}; struct pollfd p = {vmfd, POLLIN, 0};
		int r = stopping ? 0 : ppoll(&p, polls, &ts, &before); t = now_ms();
		if (stopping) { sample(); push("end", 2000); bye(); return 0; }
		if (page && generation() != seen) {
			seen = generation(); char x[256]; if (polls && r > 0) (void)!read(vmfd, x, sizeof x);
			drop(); snprintf(parent, sizeof parent, "%s", id); random_id(id); have = 0; restores++; retry_at = 0; backoff = 0;
			say("restored, new id %s, was %s\n", id, parent); sample(); push("restore", 5000); tick = t + every;
		} else if (r > 0) polls = 0; // an old driver answers at once
		else if (t >= tick) { tick = t + every; sample(); if (retry_at == 0 || t >= retry_at) push("", 5000); }
		else if (retry_at > 0 && t >= retry_at) push("", 5000);
	}
}
