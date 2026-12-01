#!/usr/bin/env python3
"""A TLS server for the boot checks, on standard input and output.

QEMU starts it for each connection the guest makes to 10.0.2.100:443
(guestfwd in tools/run-x86.sh), with the connection as its standard input
and output. It speaks TLS with the test certificate in this directory,
reads one HTTP request and answers it with a fixed text, so the checks
need no network beyond the machine.

The certificate is signed by ca.pem, a CA made for these checks only;
its key was deleted after signing, so it vouches for nothing else.
"""

import os
import ssl
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BODY = b"hello over TLS from the host\n"


def main():
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(os.path.join(HERE, "server.pem"), os.path.join(HERE, "server.key"))
    incoming, outgoing = ssl.MemoryBIO(), ssl.MemoryBIO()
    tls = context.wrap_bio(incoming, outgoing, server_side=True)

    def flush():
        data = outgoing.read()
        if data:
            os.write(1, data)

    def pump():
        """Moves more bytes from the guest in; False at its end."""
        data = os.read(0, 65536)
        if not data:
            return False
        incoming.write(data)
        return True

    def step(action):
        """Runs a TLS action, feeding it input until it can finish."""
        while True:
            try:
                result = action()
                flush()
                return result
            except ssl.SSLWantReadError:
                flush()
                if not pump():
                    sys.exit(0)

    step(tls.do_handshake)
    request = b""
    while b"\r\n\r\n" not in request:
        request += step(lambda: tls.read(4096))
    response = (
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n"
        + b"Content-Length: " + str(len(BODY)).encode() + b"\r\n"
        + b"Connection: close\r\n\r\n" + BODY
    )
    step(lambda: tls.write(response))
    try:
        tls.unwrap()
    except ssl.SSLError:
        pass
    flush()


if __name__ == "__main__":
    main()
