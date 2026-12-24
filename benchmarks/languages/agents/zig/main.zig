//! The sandbox agent in Zig, standard library only. Behaviour: ../../SPEC.md
const std = @import("std");
const linux = std.os.linux;
const mem = std.mem;
const collect = @import("collect.zig");
const send = @import("send.zig");

var stopping: bool = false;
fn onTerm(_: linux.SIG) callconv(.c) void {
    @atomicStore(bool, &stopping, true, .monotonic);
}

pub fn say(comptime fmt: []const u8, args: anytype) void {
    var b: [512]u8 = undefined;
    const s = std.fmt.bufPrint(&b, "watchfor-sandbox: " ++ fmt ++ "\n", args) catch return;
    _ = linux.write(2, s.ptr, s.len);
}
pub fn die(s: []const u8) noreturn {
    say("{s}", .{s});
    linux.exit_group(2);
}
pub fn random(b: []u8) void {
    var n: usize = 0;
    while (n < b.len) {
        const r = linux.getrandom(b.ptr + n, b.len - n, 0);
        switch (linux.errno(r)) {
            .SUCCESS => n += r,
            .INTR => {},
            else => die("no random numbers"),
        }
    }
}
pub fn nowMs() f64 {
    var t: linux.timespec = undefined;
    _ = linux.clock_gettime(.MONOTONIC, &t);
    return @as(f64, @floatFromInt(t.sec)) * 1e3 + @as(f64, @floatFromInt(t.nsec)) / 1e6;
}

/// A text of at most 255 bytes.
pub const Text = struct {
    b: [255]u8 = undefined,
    len: u8 = 0,
    pub fn set(t: *Text, s: []const u8) void {
        if (s.len > t.b.len) die("host, token and id: 1 to 255 characters");
        @memcpy(t.b[0..s.len], s);
        t.len = @intCast(s.len);
    }
    pub fn str(t: *const Text) []const u8 {
        return t.b[0..t.len];
    }
};
pub var host: Text = .{};
pub var token: Text = .{};
pub var id: Text = .{};
pub var parent: Text = .{};
pub var addr: ?std.Io.net.IpAddress = null;
pub var port: u16 = 443;
pub var backoff_max: f64 = 60000;
pub var began: f64 = 0;

fn randomId() void {
    var b: [8]u8 = undefined;
    random(&b);
    id.set(&std.fmt.bytesToHex(b, .lower));
}
fn envMs(env: std.process.Environ, key: []const u8, default: f64) f64 {
    const n = std.fmt.parseInt(u32, env.getPosix(key) orelse "", 10) catch 0;
    return if (n > 0) @floatFromInt(n) else default;
}
fn settings(env: std.process.Environ) void {
    var u: []const u8 = env.getPosix("WATCHFOR_URL") orelse "";
    if (u.len == 0) u = "https://ingest.lab";
    u = mem.cutPrefix(u8, u, "https://") orelse die("WATCHFOR_URL must start with https://");
    if (mem.findScalar(u8, u, '/')) |i| u = u[0..i];
    if (mem.cutScalar(u8, u, ':')) |p| {
        u = p[0];
        port = std.fmt.parseInt(u16, p[1], 10) catch 443;
    }
    host.set(u);
    token.set(env.getPosix("WATCHFOR_TOKEN") orelse "");
    if (u.len == 0 or mem.findAny(u8, token.str(), "\r\n") != null) die("host, token and id: 1 to 255 characters");
    id.set(env.getPosix("WATCHFOR_ID") orelse "");
    for (id.b[0..id.len]) |*c| c.* = collect.okChar(c.*);
    if (id.len == 0) randomId();
    if (env.getPosix("WATCHFOR_ADDR")) |a| if (a.len > 0) {
        addr = std.Io.net.IpAddress.parseLiteral(a) catch die("bad WATCHFOR_ADDR");
    };
    backoff_max = envMs(env, "WATCHFOR_BACKOFF_MAX_MS", 60000);
}

/// The page of the vmclock device: the hypervisor changes it when a snapshot is restored, and wakes poll(2).
const Generation = struct {
    fd: i32 = -1,
    page: ?[*]const volatile u8 = null,
    polls: bool = false,
    seen: u64 = 0,

    fn open() Generation {
        var g: Generation = .{};
        const f = linux.open("/dev/vmclock0", .{ .CLOEXEC = true }, 0);
        if (linux.errno(f) != .SUCCESS) return g;
        g.fd = @intCast(f);
        const p = linux.mmap(null, std.heap.pageSize(), .{ .READ = true }, .{ .TYPE = .SHARED }, g.fd, 0);
        if (linux.errno(p) != .SUCCESS) return g;
        g.page = @ptrFromInt(p);
        g.polls = true;
        g.seen = g.now();
        return g;
    }
    fn now(g: *const Generation) u64 {
        const p = g.page orelse return g.seen;
        const at104: *const volatile u64 = @ptrCast(@alignCast(p + 104));
        const at16: *const volatile u64 = @ptrCast(@alignCast(p + 16));
        return at104.* +% at16.*;
    }
};

pub fn main(init: std.process.Init.Minimal) void {
    began = nowMs();
    const param: linux.sched_param = .{ .priority = 0 };
    if (linux.errno(linux.sched_setscheduler(0, .{ .mode = .IDLE }, &param)) != .SUCCESS) _ = linux.syscall3(.setpriority, 0, 0, 19);
    const env = init.environ;
    settings(env);
    var block = linux.sigemptyset();
    var mask: linux.sigset_t = undefined;
    linux.sigaddset(&block, .TERM);
    linux.sigaddset(&block, .INT);
    _ = linux.sigprocmask(linux.SIG.BLOCK, &block, &mask);
    linux.sigdelset(&mask, .TERM);
    linux.sigdelset(&mask, .INT);
    const act: linux.Sigaction = .{ .handler = .{ .handler = onTerm }, .mask = linux.sigemptyset(), .flags = 0 };
    _ = linux.sigaction(.TERM, &act, null);
    _ = linux.sigaction(.INT, &act, null);
    const ignore: linux.Sigaction = .{ .handler = .{ .handler = linux.SIG.IGN }, .mask = linux.sigemptyset(), .flags = 0 };
    _ = linux.sigaction(.PIPE, &ignore, null);

    collect.start();
    const every = envMs(env, "WATCHFOR_EVERY_MS", 15000);
    const ca: ?[:0]const u8 = if (env.getPosix("WATCHFOR_CA")) |p| (if (p.len > 0) p else null) else null;
    if (mem.eql(u8, env.getPosix("WATCHFOR_CHECK") orelse "", "1")) {
        _ = collect.sample();
        _ = linux.nanosleep(&.{ .sec = 1, .nsec = 0 }, null);
        send.keep(collect.sample());
        const body = send.request("check");
        _ = linux.write(1, body.ptr, body.len);
        _ = linux.write(1, "\n", 1);
        send.start(ca);
        const ok = send.push("check", 5000);
        send.close();
        linux.exit_group(if (ok) 0 else 1);
    }
    send.keep(collect.sample());
    send.start(ca);
    _ = send.push("start", 5000);
    var gen: Generation = .open();
    var tick = began + 1000;
    while (true) {
        var t = nowMs();
        const next = @max(if (send.retry_at) |r| @min(r, tick) else tick, t);
        const ns: u64 = @intFromFloat((next - t) * 1e6);
        var p: [1]linux.pollfd = .{.{ .fd = gen.fd, .events = linux.POLL.IN, .revents = 0 }};
        var ts: linux.timespec = .{ .sec = @intCast(ns / 1_000_000_000), .nsec = @intCast(ns % 1_000_000_000) };
        const r = if (@atomicLoad(bool, &stopping, .monotonic)) 0 else linux.ppoll(&p, @intFromBool(gen.polls), &ts, &mask);
        const ready = linux.errno(r) == .SUCCESS and r > 0;
        t = nowMs();
        if (@atomicLoad(bool, &stopping, .monotonic)) {
            send.keep(collect.sample());
            _ = send.push("end", 2000);
            send.close();
            linux.exit_group(0);
        }
        const g = gen.now();
        if (g != gen.seen) {
            gen.seen = g;
            var x: [256]u8 = undefined;
            if (ready) _ = linux.read(gen.fd, &x, x.len);
            send.restored();
            parent = id;
            randomId();
            say("restored, new id {s}, was {s}", .{ id.str(), parent.str() });
            collect.forget();
            send.keep(collect.sample());
            _ = send.push("restore", 5000);
            tick = t + every;
        } else if (ready) {
            gen.polls = false; // an old driver answers at once
        } else if (t >= tick) {
            tick = t + every;
            send.keep(collect.sample());
            if (send.retry_at == null or t >= send.retry_at.?) _ = send.push("", 5000);
        } else if (send.retry_at != null and t >= send.retry_at.?) _ = send.push("", 5000);
    }
}
