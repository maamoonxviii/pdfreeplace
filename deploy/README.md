# Putting pdfreeplace online

pdfreeplace is a static site: `build.sh` writes everything to `dist`
(about 2.7 MB compressed). Every file is opened, changed and checked in the
visitor's browser, so the server only hands out these files. It sees no PDFs,
no fonts and no passwords, and keeps nothing.

1. Build: `build.sh`.
2. Copy `dist/` to the web server (for example `rsync -a --delete dist/ host:/var/www/pdf-editor/`).
3. Write the security policy for this build:
   `python3 deploy/csp.py /var/www/pdf-editor --nginx > /etc/nginx/snippets/pdf-editor-csp.conf`.
   Only the site's own files may run, plus the two scripts inside `index.html`, by hash.
4. Use `nginx-site.conf.example` as the site, with its headers snippet, then `nginx -t && systemctl reload nginx`.

It works from any address or folder (the page refers to its files relatively).
Checked: the whole replace flow, page drawing and the engine's worker run under
this policy with no errors.
