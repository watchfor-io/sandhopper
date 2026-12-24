//! One kept-alive TLS 1.3 connection, a buffer of 20 batches, retry with backoff.
const std = @import("std");
const linux = std.os.linux;
const mem = std.mem;
const tls = std.crypto.tls;
const Io = std.Io;
const main = @import("main.zig");
const collect = @import("collect.zig");
const say = main.say;

const gpa = std.heap.page_allocator;
var threaded: Io.Threaded = .init_single_threaded; // for the name lookup and the lock std's TLS client asks for
var bundle: std.crypto.Certificate.Bundle = .empty;
var lock: Io.RwLock = .init;
var kept: [20][4096]u8 = undefined;
var lens: [20]usize = undefined;
var nkept: usize = 0;
var req_buf: [20 * 4096 + 2048]u8 = undefined;
var req: []const u8 = "";
var accepted = false;
var used_before = false; // an answer already came over this connection
var backoff: f64 = 0;
pub var retry_at: ?f64 = null; // a push failed, the next try is then

var fd: i32 = -1;
var deadline: f64 = 0;
var tls_client: tls.Client = undefined;
var from_net: Io.Reader = undefined;
var to_net: Io.Writer = undefined;
var bufs: [4][tls.Client.min_buffer_len]u8 = undefined;
var late = false;

pub fn keep(b: []const u8) void {
    if (nkept == kept.len) {
        @memmove(kept[0 .. kept.len - 1], kept[1..]);
        @memmove(lens[0 .. lens.len - 1], lens[1..]);
        nkept -= 1;
    }
    @memcpy(kept[nkept][0..b.len], b);
    lens[nkept] = b.len;
    nkept += 1;
}

/// Reads the CA certificates: the built-in ones, or a PEM file instead of them.
pub fn start(ca: ?[:0]const u8) void {
    var pem: []const u8 = if (ca) |p| collect.read(p, false) else @embedFile("ca.pem");
    const base64 = std.base64.standard.decoderWithIgnore(" \t\r\n");
    var ts: linux.timespec = undefined;
    _ = linux.clock_gettime(.REALTIME, &ts);
    while (mem.cut(u8, pem, "-----BEGIN CERTIFICATE-----")) |a| {
        const b = mem.cut(u8, a[1], "-----END CERTIFICATE-----") orelse break;
        pem = b[1];
        const at: u32 = @intCast(bundle.bytes.items.len);
        const room = bundle.bytes.addManyAsSlice(gpa, b[0].len) catch main.die("no memory");
        const n = base64.decode(room, b[0]) catch 0;
        bundle.bytes.items.len = at + n;
        if (n > 0) bundle.parseCert(gpa, at, ts.sec) catch {
            bundle.bytes.items.len = at;
        };
    }
    if (bundle.map.count() == 0) main.die("no CA certificate");
}

fn ready(events: i16) bool {
    while (true) {
        const left = deadline - main.nowMs();
        if (left <= 0) {
            late = true;
            return false;
        }
        var p: [1]linux.pollfd = .{.{ .fd = fd, .events = events, .revents = 0 }};
        const r = linux.poll(&p, 1, @intFromFloat(left + 1));
        if (linux.errno(r) == .SUCCESS and r > 0) return true;
    }
}
fn netStream(_: *Io.Reader, w: *Io.Writer, limit: Io.Limit) Io.Reader.StreamError!usize {
    const b = limit.slice(try w.writableSliceGreedy(1));
    while (true) {
        if (!ready(linux.POLL.IN)) return error.ReadFailed;
        const r = linux.recvfrom(fd, b.ptr, b.len, 0, null, null);
        switch (linux.errno(r)) {
            .SUCCESS => {
                if (r == 0) return error.EndOfStream;
                w.advance(r);
                return r;
            },
            .INTR, .AGAIN => {},
            else => return error.ReadFailed,
        }
    }
}
fn sendAll(all: []const u8) Io.Writer.Error!void {
    var b = all;
    while (b.len > 0) {
        if (!ready(linux.POLL.OUT)) return error.WriteFailed;
        const r = linux.sendto(fd, b.ptr, b.len, linux.MSG.NOSIGNAL, null, 0);
        switch (linux.errno(r)) {
            .SUCCESS => b = b[r..],
            .INTR, .AGAIN => {},
            else => return error.WriteFailed,
        }
    }
}
fn netDrain(w: *Io.Writer, data: []const []const u8, splat: usize) Io.Writer.Error!usize {
    try sendAll(w.buffered());
    w.end = 0;
    var n: usize = 0;
    for (data[0 .. data.len - 1]) |d| {
        try sendAll(d);
        n += d.len;
    }
    for (0..splat) |_| {
        try sendAll(data[data.len - 1]);
        n += data[data.len - 1].len;
    }
    return n;
}

fn drop() void {
    if (fd >= 0) _ = linux.close(fd);
    fd = -1;
}
pub fn close() void {
    if (fd < 0) return;
    deadline = main.nowMs() + 1000;
    if (tls_client.end()) |_| to_net.flush() catch {} else |_| {}
    drop();
}
pub fn restored() void {
    drop(); // without a word: the peer has forgotten us
    backoff = 0;
    retry_at = null;
}

fn connect(a: Io.net.IpAddress) !void {
    var in4: linux.sockaddr.in = undefined;
    var in6: linux.sockaddr.in6 = undefined;
    var family: u32 = linux.AF.INET;
    var sa: *const anyopaque = &in4;
    var len: linux.socklen_t = @sizeOf(linux.sockaddr.in);
    switch (a) {
        .ip4 => |x| in4 = .{ .port = mem.nativeToBig(u16, x.port), .addr = @bitCast(x.bytes) },
        .ip6 => |x| {
            in6 = .{ .port = mem.nativeToBig(u16, x.port), .flowinfo = x.flow, .addr = x.bytes, .scope_id = x.interface.index };
            family = linux.AF.INET6;
            sa = &in6;
            len = @sizeOf(linux.sockaddr.in6);
        },
    }
    const s = linux.socket(family, linux.SOCK.STREAM | linux.SOCK.NONBLOCK | linux.SOCK.CLOEXEC, 0);
    if (linux.errno(s) != .SUCCESS) return error.NoSocket;
    fd = @intCast(s);
    errdefer drop();
    const one: u32 = 1;
    _ = linux.setsockopt(fd, linux.IPPROTO.TCP, linux.TCP.NODELAY, mem.asBytes(&one), 4);
    switch (linux.errno(linux.connect(fd, sa, len))) {
        .SUCCESS => return,
        .INPROGRESS => {},
        else => return error.ConnectFailed,
    }
    if (!ready(linux.POLL.OUT)) return error.ConnectTimedOut;
    var e: i32 = 0;
    var el: linux.socklen_t = 4;
    _ = linux.getsockopt(fd, linux.SOL.SOCKET, linux.SO.ERROR, mem.asBytes(&e), &el);
    if (e != 0) return error.ConnectFailed;
}

fn dial(limit: f64) !void {
    const io = threaded.io();
    var found: [32]Io.net.IpAddress = undefined;
    var n: usize = 0;
    if (main.addr) |a| {
        found[0] = a;
        n = 1;
    } else {
        var room: [32]Io.net.HostName.LookupResult = undefined;
        var q: Io.Queue(Io.net.HostName.LookupResult) = .init(&room);
        const name: Io.net.HostName = try .init(main.host.str());
        try name.lookup(io, &q, .{ .port = main.port });
        while (n < found.len) switch (q.getOne(io) catch break) {
            .address => |a| {
                found[n] = a;
                n += 1;
            },
            else => {},
        };
    }
    deadline = main.nowMs() + limit;
    var last: anyerror = error.NoAddress;
    for (found[0..n]) |a| if (connect(a)) |_| break else |e| {
        last = e;
    };
    if (fd < 0) return last;
    used_before = false;
    from_net = .{ .vtable = &.{ .stream = netStream }, .buffer = &bufs[0], .seek = 0, .end = 0 };
    to_net = .{ .vtable = &.{ .drain = netDrain }, .buffer = &bufs[1] };
    var entropy: [tls.Client.Options.entropy_len]u8 = undefined;
    main.random(&entropy);
    defer std.crypto.secureZero(u8, &entropy);
    var ts: linux.timespec = undefined;
    _ = linux.clock_gettime(.REALTIME, &ts);
    tls_client = try .init(&from_net, &to_net, .{
        .host = .{ .explicit = main.host.str() },
        .ca = .{ .bundle = .{ .gpa = gpa, .io = io, .lock = &lock, .bundle = &bundle } },
        .read_buffer = &bufs[2],
        .write_buffer = &bufs[3],
        .entropy = &entropy,
        .realtime_now = .{ .nanoseconds = @as(i96, ts.sec) * std.time.ns_per_s },
    });
    if (tls_client.tls_version != .tls_1_3) return error.OnlyTls12; // std's client offers 1.2 as well and cannot be told not to
}

fn exchange(limit: f64) !u16 {
    late = false;
    if (fd < 0) try dial(limit) else deadline = main.nowMs() + limit;
    try tls_client.writer.writeAll(req);
    try tls_client.writer.flush();
    try to_net.flush();
    const r = &tls_client.reader;
    const end = while (true) {
        if (mem.find(u8, r.buffered(), "\r\n\r\n")) |i| break i;
        if (r.bufferedLen() > 8192) return error.AnswerTooLong;
        try r.fillMore();
    };
    const h = r.buffered()[0 .. end + 2];
    if (end > 8192) return error.AnswerTooLong;
    if (end < 12 or !mem.startsWith(u8, h, "HTTP/1.") or h[8] != ' ' or h[9] < '1' or (h[12] != ' ' and h[12] != '\r')) return error.NotHttp;
    var code: u16 = 0;
    for (h[9..12]) |c| code = if (c >= '0' and c <= '9') code * 10 + (c - '0') else return error.NotHttp;
    var left: ?usize = null;
    var closing = false;
    var lines = mem.splitSequence(u8, h, "\r\n");
    _ = lines.next();
    while (lines.next()) |l| {
        const p = mem.cutScalar(u8, l, ':') orelse continue;
        const value = mem.trim(u8, p[1], " \t");
        if (std.ascii.eqlIgnoreCase(p[0], "content-length")) {
            if (value.len == 0 or value.len > 5) return error.BadContentLength;
            var n: usize = 0;
            for (value) |c| n = if (c >= '0' and c <= '9') n * 10 + (c - '0') else return error.BadContentLength;
            if (n > 65536) return error.BadContentLength;
            left = n;
        }
        if (std.ascii.eqlIgnoreCase(p[0], "transfer-encoding")) closing = true;
        if (std.ascii.eqlIgnoreCase(p[0], "connection") and std.ascii.eqlIgnoreCase(value, "close")) closing = true;
    }
    r.toss(end + 4);
    if (!closing) if (left) |*n| {
        while (n.* > 0) {
            if (r.bufferedLen() == 0) try r.fillMore();
            const k = @min(r.bufferedLen(), n.*);
            r.toss(k);
            n.* -= k;
        }
    };
    used_before = true;
    if (left == null or closing or r.bufferedLen() > 0) close();
    return code;
}

/// Builds the request; returns the body.
pub fn request(why: []const u8) []const u8 {
    var head: [1200]u8 = undefined;
    var j: Io.Writer = .fixed(&head);
    const arch = if (@import("builtin").cpu.arch == .aarch64) "arm64" else "amd64";
    j.print("{{\"v\":1,\"agent\":\"lab-zig\",\"host\":{{\"id\":\"{s}\",\"name\":\"sandbox-{s}\",\"tags\":{{\"kind\":\"sandbox\"", .{ main.id.str(), main.id.str() }) catch {};
    if (main.parent.len > 0) j.print(",\"restored_from\":\"{s}\"", .{main.parent.str()}) catch {};
    if (why.len > 0) j.print(",\"why\":\"{s}\"", .{why}) catch {};
    j.writeAll("},\"arch\":\"" ++ arch ++ "\"},\"samples\":[") catch {};
    var n = j.end + 2 + nkept - 1;
    for (lens[0..nkept]) |l| n += l;
    var w: Io.Writer = .fixed(&req_buf);
    w.print("POST /v1/agent/metrics HTTP/1.1\r\nHost: {s}\r\nAuthorization: Bearer {s}\r\nContent-Type: application/json\r\nUser-Agent: watchfor-sandbox/zig\r\nContent-Length: {d}\r\n\r\n", .{ main.host.str(), main.token.str(), n }) catch {};
    const body = w.end;
    w.writeAll(j.buffered()) catch {};
    for (kept[0..nkept], lens[0..nkept], 0..) |*k, l, i| {
        if (i > 0) w.writeByte(',') catch {};
        w.writeAll(k[0..l]) catch {};
    }
    w.writeAll("]}") catch {};
    req = w.buffered();
    return req[body..];
}

pub fn push(why: []const u8, limit: f64) bool {
    if (nkept == 0) {
        retry_at = null;
        return false;
    }
    _ = request(why);
    const again = fd >= 0 and used_before and !mem.eql(u8, why, "end");
    const first = exchange(limit);
    const result = if (first) |c| c else |e| r: {
        drop();
        break :r if (again) exchange(limit) else e;
    };
    if (result) |code| {
        if (code / 100 == 2) {
            nkept = 0;
            backoff = 0;
            retry_at = null;
            if (!accepted) say("batch accepted {d:.2} ms after the start", .{main.nowMs() - main.began});
            accepted = true;
            return true;
        }
        say("not sent: answered {d}", .{code});
        if (code == 400 or code == 413 or code == 422) nkept = 0;
    } else |e| say("not sent: {s}", .{if (late) "timed out" else @errorName(e)});
    drop();
    var r: [1]u8 = undefined;
    main.random(&r);
    backoff = @min(@max(backoff * 2, 1000), main.backoff_max);
    retry_at = main.nowMs() + backoff * (0.8 + 0.4 * @as(f64, @floatFromInt(r[0])) / 255);
    return false;
}
