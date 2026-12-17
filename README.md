
# atpage

Links and footprints on ATProto into one customizable page. 

## Features

- Links on one page; 
- Your page shows your own records from the apps your Feed shows
- Customize the styles of the page (atpage runs no page scripts: your page shares its origin with your signed-in session)
- **Feed** (`/feed`): what the people you follow publish in other ATProto apps (Leaflet, PinkSea, Popfeed, …), read straight from their repos into a record index kept in your browser (shown at once on the next visit, kept current over Jetstream), with a live "N new" counter; records Bluesky's moderation hides, and accounts you mute or block, are left out
- **Apps** (`/apps`): choose and order the apps the Feed shows, and add your own apps (custom app editor with starter templates, "Fill from records" and from the collection's published lexicon, templates imported from the app's developer or another account, and preview; rules are tested before saving)
- **Pages** (`/pages`): curated topic pages built from posts, records and links, with labels, manual order, editors and follows (`closed` and `editors` collaboration)
- **Automations** (`/automations`): rules that run in your browser: on your records or those of listed accounts, on notifications, on a schedule or by hand; steps to check, read, fetch, write records, post, call webhooks and notify; templates, a step editor with live validation, dry-run tests and a run log
- Pure web app running in your browser 

## Records

Besides `one.atpage.page`, atpage reads and writes these records in your repo (lexicons in [lexicons/app/atpage](lexicons/app/atpage)):

- `app.atpage.feedPrefs`, `app.atpage.feedApp`: Feed settings and custom apps
- `app.atpage.page`, `app.atpage.pageItem`, `app.atpage.pageReview`, `app.atpage.pageFollow`: topic pages
- `app.atpage.automation`: automations
- `app.atpage.automationRunner`: which device runs your automations (a random device id)

Automation secrets, run logs and per-device state stay in your browser (IndexedDB) and are never written to your repo.

## Automations

Automations run in your browser, on one device at a time, while atpage is open. They are public records: write credentials as `{{secret:NAME}}` (the editor warns about tokens typed in plain text), and save their values on the device. Each secret is sent only to the hosts it is allowed for. The **Device** tab on `/automations` lists this device's secrets, where each may go, and lets you revoke a host or delete a secret.

Fetch and webhook steps call other hosts straight from the browser, so they work only with hosts that accept browser requests (CORS). On the Device tab you can set a CORS proxy you run or trust (an https URL, with `{url}` where the target goes). None is set by default, and the proxy sees every request it carries, secrets included.

## Sign in

atpage signs in with **atproto OAuth**, entirely in the browser (no backend): a public client using PAR, PKCE and DPoP-bound tokens. The DPoP key is a non-extractable WebCrypto key kept in IndexedDB; tokens stay in localStorage. App passwords still work as a fallback on the sign-in page.

- **Local** (`trunk serve` on `http://127.0.0.1:3001`): uses atproto's loopback development client; nothing to set up. Open `127.0.0.1`, not `localhost` (the login page switches over).
- **Deployed**: the OAuth `client_id` is `<origin><base>/oauth-client-metadata.json`, written at build time by [scripts/oauth-metadata.sh](scripts/oauth-metadata.sh) from `ATPAGE_ORIGIN` (e.g. `https://danloh.github.io`) and `ATPAGE_BASE` (e.g. `/atpage`). The GitHub Pages workflow sets both; for a custom domain set the repository variable `PAGES_ORIGIN`. On other hosts (e.g. Vercel) set `ATPAGE_ORIGIN` in the build environment.

## Apps supported

The Feed and your page read the apps in the bundled app directory ([src/feed/catalog.json](src/feed/catalog.json)), such as Leaflet, Standard.site, PinkSea, Popfeed, Semble and NeoDB, plus any custom apps you add in `/apps`.

Welcome to suggest apps for the directory via [new issue](https://github.com/danloh/atpage/issues/new?template=new_service.md).

You can also share the styles of your atpage [here](/shared/readme.md).

## TODO 

- [X] Honor visibility, nsfw
- [x] Add links on the page  
- [x] Share styles with each other 
- [x] Social feature: Feed, topic pages
- [x] Automations
- [ ] Open pages (suggestions from anyone)
- [ ] Automations: follows / any-account triggers, hooks
