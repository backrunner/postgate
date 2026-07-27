# Cloudflare Workers deployment

The PostGate documentation site is a static svedocs build deployed as Cloudflare Worker static assets. A small Worker endpoint serves release metadata; GitHub Actions is not part of the deployment path.

## First deployment

```bash
pnpm --filter @postgate/docs cloudflare:whoami
pnpm --filter @postgate/docs run deploy:check
pnpm --filter @postgate/docs run deploy
```

The Worker name is `postgate-docs`, and `wrangler.jsonc` pins deployment to the Cloudflare account named `Alkinum`.

## Custom domain

Wrangler binds `postgate.alkinum.io` as a Worker custom domain during deployment. `workers_dev` and preview URLs are disabled, so the documentation site is served only from the custom domain.

Verify these URLs after the certificate becomes active:

- `https://postgate.alkinum.io/`
- `https://postgate.alkinum.io/docs`
- `https://postgate.alkinum.io/docs/zh`
- `https://postgate.alkinum.io/sitemap.xml`
- `https://postgate.alkinum.io/robots.txt`
- `https://postgate.alkinum.io/api/releases`

## Later deployments

Run `pnpm --filter @postgate/docs run deploy` from a clean, reviewed revision. The command checks and builds the static site before Wrangler deploys it to the configured custom domain.

Run `pnpm --filter @postgate/docs run deploy:check` to validate a deployment locally without uploading it.

## GitHub release downloads

The landing page reads `/api/releases` from the same origin, selects the newest published release that contains a supported installer, and links the download button directly to the asset's `browser_download_url`. The Worker fetches GitHub's public Releases API, keeps a five-minute edge cache, and retains a 24-hour fallback cache for temporary GitHub failures. This intentionally includes prereleases because the public beta channel may be the newest downloadable build even when no stable release exists.

Static assets bypass the Worker. Only `/api/releases` uses Worker-first routing, keeping the documentation site inexpensive and cache-friendly.

Do not add a GitHub token to the frontend or to a public Worker variable. The repository and downloadable release assets must remain publicly readable for anonymous website downloads. If both GitHub and the fallback cache are unavailable, the landing page links to GitHub Releases instead of reporting that no package exists.
