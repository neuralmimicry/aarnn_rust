# Customers: OAuth for the hosted AARNN MCP endpoint (requirements draft)

Status: draft for the Customers owners. Nothing here is implemented in
Customers, and the hosted endpoint stays off until the public-exposure review
(milestone M3). This document is the issue text to open on the Customers
service when M3 is scheduled.

## Why

Customers will connect their own Claude (or another MCP client) to AARNN with
the NeuralMimicry plugin (`/plugin install aarnn@neuralmimicry`). In hosted
mode the plugin's MCP connection is

```json
{"type": "http", "url": "https://aarnn.neuralmimicry.ai/mcp", "oauth": {"clientId": "aarnn-mcp"}}
```

The MCP client discovers the authorization server from the resource and runs
OAuth 2.1 with PKCE in the person's browser. Customers is the authorization
server; the AARNN MCP endpoint is the protected resource.

## What AARNN already does (resource side)

- Serves RFC 9728 protected-resource metadata at
  `/.well-known/oauth-protected-resource` (and `.../mcp`) when
  `NM_AARNN_MCP_HOSTED_PREVIEW=1`:
  `resource`, `authorization_servers: ["https://neuralmimicry.ai"]`,
  `scopes_supported: ["aarnn:observe", "aarnn:use", "aarnn:control"]`,
  `bearer_methods_supported: ["header"]`.
- Answers unauthenticated requests with `401` and
  `WWW-Authenticate: Bearer resource_metadata="…", scope="…"`.
- Maps `service_access` claims to scopes: `aarnn:observe` < `aarnn:use` <
  `aarnn:control`; tools check scope, risk class and approvals server-side.
- Refuses MCP on non-loopback binds when authentication is off.

## Requirements on Customers (authorization server)

1. **Metadata.** Publish RFC 8414 authorization-server metadata at
   `https://neuralmimicry.ai/.well-known/oauth-authorization-server`
   (issuer, `authorization_endpoint`, `token_endpoint`,
   `registration_endpoint` if dynamic registration is offered,
   `code_challenge_methods_supported: ["S256"]`,
   `grant_types_supported: ["authorization_code", "refresh_token"]`,
   `scopes_supported` including the three `aarnn:*` scopes,
   `token_endpoint_auth_methods_supported: ["none"]` for public clients).
2. **Public client `aarnn-mcp`.** Pre-register a public client (no secret)
   with PKCE S256 required. Redirect URIs: loopback (`http://127.0.0.1:*`,
   `http://localhost:*`, any port, per RFC 8252) for desktop clients, plus the
   exact callback URLs of the hosted MCP clients NeuralMimicry supports
   (Claude's connector callback; others as added). No wildcard HTTPS
   redirects.
3. **Resource indicators.** Accept RFC 8707 `resource=https://aarnn.neuralmimicry.ai/mcp`
   and put it in the token's `aud`. Tokens for other audiences must not work
   at AARNN, and AARNN tokens must not work elsewhere (no token passthrough).
4. **Scopes and consent.** Consent screen names the plugin and the scopes in
   plain words. Default grant: `aarnn:observe aarnn:use`. `aarnn:control` only
   for accounts whose `service_access` already allows control; never granted
   by consent alone.
5. **Tokens.** Short-lived access tokens (≤ 15 min) as signed JWTs (or
   introspectable opaque tokens) carrying `sub`, `aud`, `scope`, `exp`, the
   tenant (`owner`) and `service_access` for `aarnn`. Refresh tokens rotate on
   use, are bound to the client, and are revocable from the account page.
6. **Revocation and listing.** RFC 7009 revocation; the account page lists the
   connected clients and lets the person remove them.
7. **No payment or identity scopes.** Tokens issued to `aarnn-mcp` never carry
   billing, payment or identity-write rights (estate risk classes R3 and R4
   are denied to agents).
8. **Audit.** Token issuance, refresh and revocation for `aarnn-mcp` are
   recorded in nmchain (identity events), without token values.
9. **Rate limits.** Per-client and per-account limits on the authorize and
   token endpoints.

## M3 review checklist (AARNN side, before switching the hosted endpoint on)

- Pen test of `/mcp` behind edge-proxy and Refiner: host and origin allow-lists,
  body limits, session handling, error leakage.
- Verify tool policies: `use` tools act only on the caller's tenant;
  control tools need approval tokens; shared-brain tools propose only;
  real-robot submissions need a fresh human approval.
- nmchain `agent_action` writer configured (`NMCHAIN_AGENT_ACTION_WRITERS`)
  and R2+ fail-closed verified in production.
- Quotas per tenant (runs, CPU time, result storage) and fair share across
  tenants on the orchestrator executor.
- Prompt-injection review of tool descriptions and results (all results are
  marked untrusted; no tool executes free text).
- OAuth client registration done (this document) and the plugin's
  `hosted-preview/.mcp.json` moved into `.mcp.json`, with a version bump.
