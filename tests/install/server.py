#!/usr/bin/env python3
"""server.py PORT FOLDER: serves FOLDER on PORT over http and on PORT + 1 over TLS with FOLDER/cert.pem and key.pem.

Over TLS, /away/… leads to /good/… without TLS, and /near/… to /good/… with it."""
import functools, http.server, ssl, sys, threading

port, folder = int(sys.argv[1]), sys.argv[2]


class Handler(http.server.SimpleHTTPRequestHandler):
    def do_GET(self):
        for path, to in (("/away/", f"http://server.test:{port}/good/"), ("/near/", f"https://server.test:{port + 1}/good/")):
            if self.path.startswith(path):
                self.send_response(302)
                self.send_header("Location", to + self.path[len(path):])
                self.send_header("Content-Length", "0")
                return self.end_headers()
        super().do_GET()

    def log_message(self, *_):
        pass


handler = functools.partial(Handler, directory=folder)
plain = http.server.ThreadingHTTPServer(("127.0.0.1", port), handler)
secure = http.server.ThreadingHTTPServer(("127.0.0.1", port + 1), handler)
tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain(folder + "/cert.pem", folder + "/key.pem")
secure.socket = tls.wrap_socket(secure.socket, server_side=True, do_handshake_on_connect=False)
threading.Thread(target=plain.serve_forever, daemon=True).start()
secure.serve_forever()
