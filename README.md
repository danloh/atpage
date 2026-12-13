
# atpage

Links and footprints on ATProto into one customizable page. 

## Features

- Links on one page; 
- Feed on one page to show your footprints(selected) on ATProto 
- Customize the styles of the page　
- Inject JS to the page 
- **Feed** (`/feed`): what the people you follow publish in other ATProto apps (Leaflet, WhiteWind, PinkSea, …), read straight from their repos, with a live "N new" counter
- **Apps** (`/apps`): choose and order the apps the Feed shows, and add your own apps (custom app editor with "Fill from records", templates and preview)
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

## Services supported

- frontpage: https://frontpage.fyi
- leaflet: https://leaflet.pub  
- whitewind: https://whtwnd.com
- pinksea: https://pinksea.art 
- recipe exchange: https://recipe.exchange 
- smokesignal: https://smokesignal.events 
- grain: https://grain.social 

Welcome to submit services via [new issue](https://github.com/danloh/atpage/issues/new?template=new_service.md).

You can also share the styles and scripts of your atpage [here](/shared/readme.md).

## TODO 

- [X] Honor visibility, nsfw
- [x] Add links on the page  
- [x] Share styles and scripts with each other 
- [x] Social feature: Feed, topic pages
- [x] Automations
- [ ] Open pages (suggestions from anyone)
- [ ] Automations: follows / any-account triggers, hooks
