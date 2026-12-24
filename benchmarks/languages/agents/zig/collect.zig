//! Readings from /proc and cgroup v2.
const std = @import("std");
const linux = std.os.linux;
const mem = std.mem;
const main = @import("main.zig");

const Proc = struct { pid: u32, cpu: u64 };
const gpa = std.heap.page_allocator;
var buf: [65536]u8 = undefined; // the file read last
var frag: [4096]u8 = undefined;
var out: std.Io.Writer = undefined;
var stamp: isize = 0;
var at: f64 = 0;
var have = false;
var restores: u32 = 0;
var container = false;
var cpu_was: [8]u64 = @splat(0);
var used_was: u64 = 0;
var throttled_was: u64 = 0;
var rx_was: u64 = 0;
var tx_was: u64 = 0;
var procs: std.ArrayList(Proc) = .empty; // sorted by pid, as procfs lists them
var procs_next: std.ArrayList(Proc) = .empty;

pub fn start() void {
    container = linux.errno(linux.access("/sys/fs/cgroup/memory.max", 0)) == .SUCCESS;
}
pub fn forget() void {
    have = false;
    restores += 1;
}
pub fn okChar(c: u8) u8 {
    return if (c < 0x20 or c > 0x7e or c == '"' or c == '\\') '_' else c;
}

pub fn read(path: [*:0]const u8, once: bool) []const u8 {
    const f = linux.open(path, .{ .CLOEXEC = true }, 0);
    if (linux.errno(f) != .SUCCESS) return "";
    const fd: i32 = @intCast(f);
    defer _ = linux.close(fd);
    var n: usize = 0;
    while (n < buf.len) {
        const r = linux.read(fd, buf[n..].ptr, buf.len - n);
        if (linux.errno(r) != .SUCCESS or r == 0) break;
        n += r;
        if (once) break;
    }
    return buf[0..n];
}
fn cg(comptime name: []const u8) []const u8 {
    return read("/sys/fs/cgroup/" ++ name, false);
}

fn num(s: []const u8) u64 { // the first number after blanks and ':'
    var n: u64 = 0;
    for (mem.trimStart(u8, s, " \t:")) |c| {
        if (c < '0' or c > '9') break;
        n = n *% 10 +% (c - '0');
    }
    return n;
}
fn field(s: []const u8, key: []const u8) u64 { // the number after key at the start of a line
    var it = mem.splitScalar(u8, s, '\n');
    while (it.next()) |l| if (mem.cutPrefix(u8, l, key)) |r| return num(r);
    return 0;
}
fn nth(s: []const u8, n: usize) []const u8 {
    var it = mem.tokenizeAny(u8, s, " \t\n");
    for (0..n) |_| _ = it.next();
    return it.next() orelse "";
}
fn since(now: u64, prev: *u64) f64 {
    defer prev.* = now;
    return @floatFromInt(now -| prev.*);
}
fn float(n: u64) f64 {
    return @floatFromInt(n);
}

fn add(name: []const u8, v: f64, label: []const u8) void {
    const end = out.end;
    addFallible(name, v, label) catch {
        out.end = end; // a full buffer loses whole samples, never half of one
    };
}
fn addFallible(name: []const u8, v: f64, label: []const u8) !void {
    const m: u64 = @intFromFloat(v * 1000);
    try out.print("{s}{{\"t\":{d},\"m\":\"{s}\",\"v\":{d}", .{ if (out.end > 0) "," else "", stamp, name, m / 1000 });
    if (m % 1000 > 0) {
        try out.print(".{d:0>3}", .{m % 1000});
        while (out.buffer[out.end - 1] == '0') out.end -= 1;
    }
    if (label.len > 0) {
        try out.writeAll(",\"l\":{\"name\":\"");
        for (label[0..@min(label.len, 64)]) |c| try out.writeByte(okChar(c));
        try out.writeAll("\"}");
    }
    try out.writeByte('}');
}

/// One round of samples; valid until the next call.
pub fn sample() []const u8 {
    out = .fixed(&frag);
    var ts: linux.timespec = undefined;
    _ = linux.clock_gettime(.REALTIME, &ts);
    stamp = ts.sec;
    const now = main.nowMs();
    const dt = (now - at) / 1e3;
    if (dt <= 0) have = false;
    at = now;

    const st = read("/proc/stat", false);
    var total: f64 = 0;
    var busy: f64 = 0;
    var steal: f64 = 0;
    var it = mem.tokenizeAny(u8, st, " \t\n");
    _ = it.next();
    for (&cpu_was, 0..) |*was, i| {
        const d = since(num(it.next() orelse ""), was);
        total += d;
        if (i != 3 and i != 4) busy += d;
        if (i == 7) steal = d;
    }
    var cores = float(mem.count(u8, st, "\ncpu"));
    if (container) {
        const m = cg("cpu.max");
        if (m.len > 0 and m[0] != 'm') cores = float(num(m)) / float(@max(num(nth(m, 1)), 1));
        const s = cg("cpu.stat");
        const u = since(field(s, "usage_usec"), &used_was);
        const t = since(field(s, "throttled_usec"), &throttled_was);
        if (have and cores > 0) {
            add("cpu.usage_pct", u / 1e4 / dt / cores, "");
            add("cpu.throttled_pct", t / 1e4 / dt, "");
        }
    } else if (have and total > 0) {
        add("cpu.usage_pct", 100 * busy / total, "");
        add("cpu.steal_pct", 100 * steal / total, "");
    }
    add("cpu.cores", cores, "");

    const m = read("/proc/meminfo", false);
    var limit = field(m, "MemTotal") * 1024;
    var used = limit -| field(m, "MemAvailable") * 1024;
    var oom: u64 = 0;
    if (container) {
        const v = num(cg("memory.max"));
        if (v > 0 and v < limit) {
            limit = v;
            used = num(cg("memory.current"));
            used -|= field(cg("memory.stat"), "inactive_file");
        }
        oom = field(cg("memory.events"), "oom_kill ");
    } else oom = field(read("/proc/vmstat", false), "oom_kill ");
    add("mem.total_bytes", float(limit), "");
    add("mem.used_bytes", float(used), "");
    add("mem.used_pct", 100 * float(used) / float(@max(limit, 1)), "");
    add("mem.oom_kills", float(oom), "");
    inline for (.{ "cpu", "memory", "io" }) |r| {
        const s = if (container) cg(r ++ ".pressure") else read("/proc/pressure/" ++ r, false);
        if (mem.cut(u8, s, "avg10=")) |p| {
            const dot = mem.cutScalar(u8, p[1], '.');
            add("psi." ++ r ++ "_some_pct", float(num(p[1])) + if (dot) |d| float(num(d[1])) / 100 else 0, "");
        }
    }
    disk();

    var rx: u64 = 0;
    var tx: u64 = 0;
    var lines = mem.splitScalar(u8, read("/proc/net/dev", false), '\n');
    while (lines.next()) |l| if (mem.cutScalar(u8, l, ':')) |p| {
        if (mem.eql(u8, mem.trim(u8, p[0], " "), "lo")) continue;
        rx += num(p[1]);
        tx += num(nth(p[1], 8));
    };
    const drx = since(rx, &rx_was);
    const dtx = since(tx, &tx_was);
    if (have) {
        add("net.rx_bytes_per_s", drx / dt, "");
        add("net.tx_bytes_per_s", dtx / dt, "");
    }
    processes(dt);
    add("sys.uptime_s", float(num(read("/proc/uptime", false))), "");
    add("vm.restores", float(restores), "");
    have = true;
    return out.buffered();
}

/// The kernel's answer to statfs(2) on 64-bit machines; the standard library has none.
const Statfs = extern struct { type: i64, bsize: i64, blocks: u64, bfree: u64, bavail: u64, files: u64, ffree: u64, rest: [8]u64 };
fn statfs(path: []const u8) ?Statfs {
    var z: [256]u8 = undefined;
    if (path.len >= z.len) return null;
    @memcpy(z[0..path.len], path);
    z[path.len] = 0;
    var f: Statfs = undefined;
    return if (linux.errno(linux.syscall2(.statfs, @intFromPtr(&z), @intFromPtr(&f))) == .SUCCESS) f else null;
}

fn skipped(path: []const u8, kind: []const u8) bool {
    inline for (.{ "/proc", "/sys", "/dev", "/run", "/etc" }) |d| {
        if (mem.cutPrefix(u8, path, d)) |r| if (r.len == 0 or r[0] == '/') return true;
    }
    inline for (.{ "nfs", "cifs", "smb", "fuse", "9p", "ceph" }) |t| if (mem.startsWith(u8, kind, t)) return true; // a dead server would block statfs
    return false;
}

fn disk() void {
    const mounts = read("/proc/self/mounts", false);
    var root = false;
    var it = mem.splitScalar(u8, mounts, '\n');
    while (it.next()) |l| if (mem.eql(u8, nth(l, 1), "/")) {
        root = mem.startsWith(u8, nth(l, 3), "rw");
    };
    var best: []const u8 = if (root) "/" else "";
    var size: u64 = 0;
    it.reset();
    if (!root) while (it.next()) |l| {
        const p = nth(l, 1);
        if (!mem.startsWith(u8, nth(l, 3), "rw") or mem.eql(u8, p, "/") or skipped(p, nth(l, 2))) continue;
        const f = statfs(p) orelse continue;
        const n = f.blocks *| @as(u64, @bitCast(f.bsize));
        if (n > size) {
            size = n;
            best = p;
        }
    };
    const f = statfs(best) orelse return;
    if (f.blocks == 0) return;
    const u = float(f.blocks -| f.bfree);
    add("disk.used_pct", 100 * u / @max(u + float(f.bavail), 1), best);
    if (f.files > 0) add("disk.inodes_used_pct", 100 * float(f.files -| f.ffree) / float(f.files), best);
}

const Name = struct {
    b: [64]u8 = undefined,
    len: usize = 0,
    fn set(n: *Name, s: []const u8) void {
        n.len = @min(s.len, n.b.len);
        @memcpy(n.b[0..n.len], s[0..n.len]);
    }
};

fn processes(dt: f64) void {
    const d = linux.open("/proc", .{ .DIRECTORY = true, .CLOEXEC = true }, 0);
    if (linux.errno(d) != .SUCCESS) return;
    const fd: i32 = @intCast(d);
    defer _ = linux.close(fd);
    var count: u64 = 0;
    var zombies: u64 = 0;
    var big: u64 = 0;
    var top: u64 = 0;
    var big_name: Name = .{};
    var top_name: Name = .{};
    var was: usize = 0;
    procs_next.clearRetainingCapacity();
    var dir: [4096]u8 align(8) = undefined;
    while (true) {
        const n = linux.getdents64(fd, &dir, dir.len);
        if (linux.errno(n) != .SUCCESS or n == 0) break;
        var i: usize = 0;
        while (i < n) {
            const e: *align(1) const linux.dirent64 = @ptrCast(&dir[i]);
            const name = mem.sliceTo(dir[i + @offsetOf(linux.dirent64, "name") .. i + e.reclen], 0);
            i += e.reclen;
            const pid = std.fmt.parseInt(u32, name, 10) catch continue;
            var path: [32]u8 = undefined;
            const s = read(std.fmt.bufPrintSentinel(&path, "/proc/{d}/stat", .{pid}, 0) catch continue, true);
            const a = mem.findScalar(u8, s, '(') orelse continue;
            const b = mem.findScalarLast(u8, s, ')') orelse continue;
            if (b < a or b + 2 >= s.len) continue;
            count += 1;
            if (s[b + 2] == 'Z') zombies += 1;
            var it = mem.tokenizeScalar(u8, s[b + 2 ..], ' ');
            for (0..11) |_| _ = it.next();
            const cpu = num(it.next() orelse "") + num(it.next() orelse "");
            for (0..8) |_| _ = it.next();
            const rss = num(it.next() orelse "");
            procs_next.append(gpa, .{ .pid = pid, .cpu = cpu }) catch {};
            if (rss > big) {
                big = rss;
                big_name.set(s[a + 1 .. b]);
            }
            while (was < procs.items.len and procs.items[was].pid < pid) was += 1;
            if (was < procs.items.len and procs.items[was].pid == pid and cpu -| procs.items[was].cpu > top) {
                top = cpu - procs.items[was].cpu;
                top_name.set(s[a + 1 .. b]);
            }
        }
    }
    mem.swap(std.ArrayList(Proc), &procs, &procs_next);
    add("proc.count", float(count), "");
    add("proc.zombies", float(zombies), "");
    add("proc.top_rss_bytes", float(big * std.heap.pageSize()), big_name.b[0..big_name.len]);
    if (have) add("proc.top_cpu_pct", float(top) / dt, top_name.b[0..top_name.len]);
}
