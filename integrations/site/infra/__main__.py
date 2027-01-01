# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The project's domain: the names in front of the site, the docs and the bench.

Three names, and they are not of one kind:

  the apex      the site: pages and the scenes that play in them, static
  docs          the built documentation and the rustdoc, static
  bench         the flight bench's history server, which reads the run store

The first two are served by the edge platform itself, so their names are made
by binding a worker to a hostname rather than by writing a record: the record
that results is the platform's, and this program does not write one over it.
The third is a service somewhere else, so it is a proxied record pointing at
whatever the deployment put there, and that address is configuration.

**No zone is created here.** Registering the domain created it; this program
looks it up by name and refuses if it is not there, which is the honest
failure when the registration has not landed yet.

**No credential is created here, and none is held.** The API token comes from
the operator's environment (`CLOUDFLARE_API_TOKEN`), is read by the provider,
and reaches neither this program's config nor its state. The token a reader of
this file needs to mint is written in `README.md`, permission by permission.

Who may reach the bench is decided in front of its name, not by the server:
the server checks no identity (`docs/23-flight-bench.md` §8). That refusal is
declared here as an access application over the one hostname, so that a bench
measurement is never a publication by accident.

Config (set by `up.sh` from the environment):
  zone            the domain, e.g. `example.io`
  accountId       the account that holds it
  benchOrigin     optional: the address the bench name points at. Until the
                  history server is deployed there is nothing to point at,
                  and the name is simply not declared.
  benchViewers    optional: the e-mail addresses allowed through to the bench,
                  comma separated. Absent, the application allows nobody,
                  which is the safe end of the mistake.
"""

import pulumi
import pulumi_cloudflare as cloudflare

config = pulumi.Config()
zone_name = config.require("zone")
account_id = config.require("accountId")
bench_origin = config.get("benchOrigin")
bench_viewers = [e.strip() for e in (config.get("benchViewers") or "").split(",") if e.strip()]

# The zone exists because the domain was registered. Looking it up rather than
# declaring it means this program can never create, move or delete the domain
# itself: the worst it can do to the registration is fail to find it.
zone = cloudflare.get_zone_output(filter=cloudflare.GetZoneFilterArgs(name=zone_name))

# The bench's name, and only it. The site and the docs are bound to their
# worker by the platform, which writes their records itself; declaring them
# here too would be two owners for one name.
if bench_origin:
    bench = cloudflare.DnsRecord(
        "bench",
        zone_id=zone.zone_id,
        name=f"bench.{zone_name}",
        type="CNAME",
        content=bench_origin,
        # Proxied: the access application below only stands in front of a name
        # the platform terminates. A name resolved straight to the origin is a
        # name with nothing in front of it.
        proxied=True,
        ttl=1,
        comment="The flight bench's history server (docs/23-flight-bench.md)",
    )

    # A bench measurement belongs to whoever ran it, and the server that serves
    # it checks no identity. This is where that is made true.
    app = cloudflare.ZeroTrustAccessApplication(
        "bench-access",
        account_id=account_id,
        name="Flight bench history",
        domain=f"bench.{zone_name}",
        type="self_hosted",
        session_duration="24h",
        # Nothing is served to a session that did not come through the policy,
        # including an automated one.
        allowed_idps=[],
        auto_redirect_to_identity=False,
    )

    cloudflare.ZeroTrustAccessPolicy(
        "bench-readers",
        account_id=account_id,
        name="Readers of the bench",
        decision="allow",
        # An empty list here allows nobody. That is deliberate: a policy that
        # falls back to allowing everyone turns a missing value into a leak.
        includes=[
            cloudflare.ZeroTrustAccessPolicyIncludeArgs(
                email=cloudflare.ZeroTrustAccessPolicyIncludeEmailArgs(email=e)
            )
            for e in bench_viewers
        ],
    )

    pulumi.export("bench_hostname", f"bench.{zone_name}")

pulumi.export("zone_id", zone.zone_id)
pulumi.export("zone", zone_name)
