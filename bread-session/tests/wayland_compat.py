#!/usr/bin/env python3
"""Test-only proxy: cap host protocol announcements for Aquamarine 0.15.1.

The installed client requests protocol version 6 with version-5 interfaces.
This keeps the entirely headless Weston host usable without touching the live
desktop. File descriptors and all other protocol messages pass through.
"""
import array
import os
import selectors
import socket
import struct
import sys

listener = socket.socket(socket.AF_UNIX)
listener.bind(sys.argv[1])
listener.listen(4)
selector = selectors.DefaultSelector()
selector.register(listener, selectors.EVENT_READ)
peers = {}
buffers = {}
pending_fds = {}
registries = {}

while True:
    for key, _ in selector.select():
        src = key.fileobj
        if src is listener:
            client, _ = listener.accept()
            server = socket.socket(socket.AF_UNIX)
            server.connect(sys.argv[2])
            peers[client] = server
            peers[server] = client
            registries[client] = set()
            registries[server] = registries[client]
            for s in [client, server]:
                buffers[s] = bytearray()
                pending_fds[s] = []
                selector.register(s, selectors.EVENT_READ, s is server)
            continue
        data, ancillary, _, _ = src.recvmsg(65536, socket.CMSG_SPACE(256 * 4))
        for level, kind, values in ancillary:
            if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
                fds = array.array('i')
                fds.frombytes(values[:len(values) - len(values) % fds.itemsize])
                pending_fds[src].extend(fds)
        if not data:
            other = peers[src]
            for s in [src, other]:
                selector.unregister(s)
                for fd in pending_fds.pop(s):
                    os.close(fd)
                buffers.pop(s)
                registries.pop(s)
                peers.pop(s)
                s.close()
            continue
        buffers[src].extend(data)
        while len(buffers[src]) >= 8:
            object_id, header = struct.unpack_from('II', buffers[src])
            size, opcode = header >> 16, header & 65535
            if len(buffers[src]) < size:
                break
            message = buffers[src][:size]
            del buffers[src][:size]
            if not key.data and object_id == 1 and opcode == 1:
                registries[src].add(struct.unpack_from('I', message, 8)[0])
            if object_id in registries[src] and opcode == 0 and size >= 20:
                length = struct.unpack_from('I', message, 12)[0]
                interface = bytes(message[16:16 + length]).rstrip(b'\0')
                if interface in [b'wl_compositor', b'xdg_wm_base']:
                    offset = 16 + ((length + 3) // 4) * 4
                    version = struct.unpack_from('I', message, offset)[0]
                    struct.pack_into('I', message, offset, min(version, 5))
            fds = pending_fds[src]
            control = [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', fds))] if fds else []
            sent = peers[src].sendmsg([message], control)
            if sent < len(message):
                peers[src].sendall(message[sent:])
            for fd in fds:
                os.close(fd)
            pending_fds[src] = []
