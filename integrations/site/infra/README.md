<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# The project's names

Three hostnames, declared from one place:

| Name | What answers it | Who may reach it |
|---|---|---|
| the apex | the site: its pages, and the scenes that play in them | anyone |
| `docs` | the built documentation and the rustdoc | anyone |
| `bench` | the flight bench's history server | the people the policy names |

The first two are static and are served by the edge platform itself. Binding a
worker to a hostname writes that hostname's record, so this program declares
neither: two owners for one record is how a name ends up pointing at last
week's deployment.

`bench` is a service elsewhere, so it is a proxied record pointing at whatever
the deployment put there — and an access application in front of it, because
the history server checks no identity of its own (`docs/23-flight-bench.md`
§8). A bench measurement is ours; it should never become a publication because
nobody remembered to put anything in front of it.

## The token

The program reads `CLOUDFLARE_API_TOKEN` from the environment. It never writes
it to the stack's config or state, so the state file holds no secret value.

Mint the token against **this zone and this account only**, with these
permissions and nothing more:

| Scope | Permission | Why |
|---|---|---|
| Zone → Zone | Read | to look the zone up by name |
| Zone → DNS | Edit | to declare `bench` |
| Account → Access: Apps and Policies | Edit | the application in front of `bench` |

Two settings worth getting right while minting it:

- **Zone Resources**: *Include → Specific zone → the one domain.* Not "all
  zones from an account": a token that can edit every zone is a token whose
  blast radius is every name anyone owns.
- **Client IP Address Filtering** and **TTL**: leave them unless there is a
  reason. A token that expires in the middle of a deployment costs more than
  it protects, and the scope above is already narrow.

The token is pasted once into the operator's environment. It belongs in a
password manager or the machine's keychain, never in a file of this
repository, never in a commit, and never in a shell history — read it into the
environment from the keychain rather than typing it:

```sh
export CLOUDFLARE_API_TOKEN="$(security find-generic-password -w -s tuile-cloudflare -a tuile)"
```

## Use

```sh
export TUILE_SITE_ZONE=example.io
export TUILE_SITE_ACCOUNT=<the account id>
export PULUMI_CONFIG_PASSPHRASE=<a passphrase for the stack>

integrations/site/infra/up.sh          # preview: says what it would change
integrations/site/infra/up.sh --yes    # apply
```

Until the history server is deployed there is nothing for `bench` to point at,
so leave `TUILE_BENCH_ORIGIN` unset: the name, the application and the policy
are then not declared at all. That is better than a name that resolves to
nothing, which looks like an outage rather than like work not yet done.

When it is deployed:

```sh
export TUILE_BENCH_ORIGIN=<the address the deployment put there>
export TUILE_BENCH_VIEWERS=<who may read it, comma separated>
```

An absent `TUILE_BENCH_VIEWERS` makes a policy that allows **nobody**. That is
deliberate: a policy that treats a missing value as "everyone" turns a typo
into a leak.

## What this program will not do

- It does not register, transfer or delete a domain. It looks the zone up, so
  a registration that has not landed yet fails the run.
- It does not create a credential, and holds none.
- It does not deploy the site, the documentation or the bench. It declares the
  names those deployments answer to.
