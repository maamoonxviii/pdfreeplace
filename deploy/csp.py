#!/usr/bin/env python3
"""Print the Content-Security-Policy for a build (dist): only this site's own
files may run, plus the two small scripts inside index.html, named by their hash.
Run after every build: the page's loader script changes with each one.

    python3 deploy/csp.py [dist] > /etc/nginx/snippets/pdf-editor-csp.conf  (with --nginx)
"""
import base64
import hashlib
import re
import sys
from pathlib import Path

args = [a for a in sys.argv[1:] if not a.startswith("--")]
dist = Path(args[0] if args else Path(__file__).resolve().parent.parent / "dist")
html = (dist / "index.html").read_text()
hashes = [
    "'sha256-" + base64.b64encode(hashlib.sha256(body.encode()).digest()).decode() + "'"
    for body in re.findall(r"<script(?![^>]*\bsrc=)[^>]*>(.*?)</script>", html, re.S)
]
policy = "; ".join([
    "default-src 'self'",
    "script-src 'self' 'wasm-unsafe-eval' " + " ".join(hashes),
    "worker-src 'self'",
    "style-src 'self' 'unsafe-inline'",   # the page sets positions with style attributes
    "img-src 'self' data: blob:",
    "font-src 'self'",
    "connect-src 'self'",
    "object-src 'none'",
    "base-uri 'self'",
    "form-action 'none'",
    "frame-ancestors 'none'",
])
if "--nginx" in sys.argv:
    print(f'add_header Content-Security-Policy "{policy}" always;')
else:
    print(policy)
