#!/usr/bin/env python3
"""server.py PORT FOLDER: takes reports over TLS 1.3 and writes each as a line of JSON into FOLDER/log. FOLDER has cert.pem and key.pem."""
import http.server, json, socketserver, ssl, sys, time

port, folder = int(sys.argv[1]), sys.argv[2]
log = open(folder + "/log", "a", buffering=1)


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_POST(self):
        report = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        log.write(json.dumps({"at": time.time(), "report": report}) + "\n")
        body = b'{"ok":true,"every":5}'
        self.send_response(202)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


server = Server(("127.0.0.1", port), Handler)
tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.minimum_version = ssl.TLSVersion.TLSv1_3
tls.load_cert_chain(folder + "/cert.pem", folder + "/key.pem")
server.socket = tls.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
server.serve_forever()
