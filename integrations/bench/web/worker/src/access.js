// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Verification of the access token an access policy in front of the worker
// hands it (header `Cf-Access-Jwt-Assertion`): an RS256 JWT, signed with a key
// of the policy's team domain, for one application (the audience tag).
// Nothing here trusts a header's mere presence: signature, issuer, audience and
// validity window are all checked, with the platform's WebCrypto.

const b64 = (s) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/').padEnd(Math.ceil(s.length / 4) * 4, '=')), (c) => c.charCodeAt(0));
const json = (s) => JSON.parse(new TextDecoder().decode(b64(s)));

/**
 * Verify `token`. `keys` is the JWKS `keys` array; `team` the team domain
 * (`<name>.cloudflareaccess.com`); `aud` the application's audience tag;
 * `now` Unix seconds. Resolves to the payload, or throws an Error naming what
 * is wrong (never echoing the token).
 */
export async function verifyAccessToken(token, { keys, team, aud, now }) {
  const parts = typeof token === 'string' ? token.split('.') : [];
  if (parts.length !== 3) throw new Error('malformed token');
  let header;
  let payload;
  try {
    header = json(parts[0]);
    payload = json(parts[1]);
  } catch {
    throw new Error('malformed token');
  }
  if (header.alg !== 'RS256') throw new Error('unexpected algorithm');
  const jwk = keys.find((k) => k.kid === header.kid && k.kty === 'RSA');
  if (!jwk) throw new Error('unknown signing key');
  const key = await crypto.subtle.importKey('jwk', jwk, { name: 'RSASSA-PKCS1-v1_5', hash: 'SHA-256' }, false, ['verify']);
  const ok = await crypto.subtle.verify('RSASSA-PKCS1-v1_5', key, b64(parts[2]), new TextEncoder().encode(`${parts[0]}.${parts[1]}`));
  if (!ok) throw new Error('bad signature');
  if (payload.iss !== `https://${team}`) throw new Error('wrong issuer');
  const auds = Array.isArray(payload.aud) ? payload.aud : [payload.aud];
  if (!auds.includes(aud)) throw new Error('wrong audience');
  if (typeof payload.exp !== 'number' || payload.exp <= now) throw new Error('token expired');
  if (typeof payload.nbf === 'number' && payload.nbf > now) throw new Error('token not yet valid');
  return payload;
}

let cache = { at: 0, team: '', keys: [] };
const TTL_S = 600;
const REFETCH_MIN_S = 60;

/** The team's signing keys, cached; an unknown `kid` refetches at most once a minute. */
export async function signingKeys(team, kid, now, fetchFn = fetch) {
  const fresh = cache.team === team && now - cache.at < TTL_S;
  const known = cache.keys.some((k) => k.kid === kid);
  if (fresh && (known || now - cache.at < REFETCH_MIN_S)) return cache.keys;
  const res = await fetchFn(`https://${team}/cdn-cgi/access/certs`);
  if (!res.ok) throw new Error(`cannot fetch signing keys: ${res.status}`);
  cache = { at: now, team, keys: (await res.json()).keys ?? [] };
  return cache.keys;
}

/** The `kid` of a token's header, or undefined. */
export function tokenKid(token) {
  try {
    return json(String(token).split('.')[0]).kid;
  } catch {
    return undefined;
  }
}

/** Forget the cached keys (tests). */
export function resetKeyCache() {
  cache = { at: 0, team: '', keys: [] };
}
