# Portal screenshots

The gallery in the root [`README.md`](../../../README.md) is captured from the
demo stack.

| What | Value |
| --- | --- |
| Stack | kind deployment at `https://portal.cookie433.messwithdns.com` |
| Users | `alice` (publisher), `bob` (consumer), `carol` (admin); password = username |
| Data | gateway `public`, product `greetings`, consumer `bob-greetings` |
| Capture | `node scripts/portal-screenshots.mjs` |

The script writes full-resolution PNGs to `artifact/screenshots/` (gitignored)
and 1600×1000 WebPs to this directory. It needs Chrome/Chromium and ImageMagick
with WebP support; the demo data comes from `scripts/kind-deploy.sh`,
`scripts/keycloak-demo.sh`, and `scripts/bff-demo.sh`.

Override the defaults with `PORTAL_BASE`, `GATEWAY`, `PRODUCT`, `CONSUMER`,
`PUBLISHER_USER`, `CONSUMER_USER`, `ADMIN_USER`, `CHROME`, `SHOT_DIR`, or
`GALLERY_DIR`.

The publisher Subscriptions tab defaults to the `pending` filter; the script
switches it to `all` so the approved demo subscription is visible.
