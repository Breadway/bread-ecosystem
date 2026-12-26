#!/usr/bin/env python3
"""Run a separately installed Klipper MCP checkout, without copying its config."""

import hmac
import os
from pathlib import Path
import sys


def main():
    key = os.environ.get("KLIPPER_MCP_TOKEN", "").strip()
    if len(key) < 32 or not key.isascii():
        sys.exit("Set KLIPPER_MCP_TOKEN to a random ASCII secret of at least 32 bytes")
    root = Path(os.environ.get("KLIPPER_MCP_ROOT", ""))
    if not root.is_absolute() or not all(
        (root / p).is_file() for p in ("config.py", "server.py", "moonraker.py")
    ):
        sys.exit(
            "Set KLIPPER_MCP_ROOT to an absolute path to a configured Klipper MCP checkout"
        )
    if sys.prefix == sys.base_prefix and (root / "venv/bin/python").is_file():
        os.execv(
            root / "venv/bin/python", [str(root / "venv/bin/python"), "-I", __file__]
        )
    sys.path.insert(0, str(root))
    from aiohttp import web
    import config

    config.MCP_HOST = "127.0.0.1"
    config.API_KEY = key
    import server

    @web.middleware
    async def require_key(request, handler):
        supplied = request.headers.get("X-API-Key", "").encode()
        if "Origin" in request.headers or not hmac.compare_digest(
            supplied, key.encode()
        ):
            raise web.HTTPUnauthorized()
        return await handler(request)

    app = server.create_app()
    app.middlewares.insert(0, require_key)
    web.run_app(app, host="127.0.0.1", port=config.MCP_PORT)


if __name__ == "__main__":
    main()
