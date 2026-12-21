# Immich ML may run on another machine on the network

The spec kept the optional Immich ML endpoint to loopback, so image Attachments never left the machine. But Immich ML needs a GPU or a good CPU and several gigabytes of models, and people who already run Immich usually run it on a home server, not on the desktop where Thunderbird is. So the endpoint may now be any host name or IP address over plain `http://`, such as `http://immich.lan:3003`. What the daemon still refuses: any scheme but `http`, user info, a path, a query, and an unspecified or multicast address. It still sends requests only to that endpoint, with no proxy and no redirects. `localhost` is still taken as `127.0.0.1` without a lookup; any other name is looked up on each call. Daemon IPC is unchanged: a Unix socket, never a network listener.

## Considered Options

- **Keep loopback only, and have people tunnel to their server** (`ssh -L 3003:localhost:3003 server`): rejected. The tunnel has to be up whenever Thunderbird indexes, and Visual Search fails silently when it isn't.
- **Allow `https://` as well**: not now. It needs TLS in the daemon (ureq's rustls feature and its dependencies) for a service that Immich itself serves only over plain HTTP; a reverse proxy in front of it would be the user's own. It can be added without changing this decision.
- **Allow private addresses only** (RFC 1918, `fc00::/7`, `.local`): rejected. A host name's address is only known when it is looked up, which happens on every call, so the check would be either wrong or a second lookup that can disagree with ureq's; and the setting is the user's own, made in their own search tab.

## Consequences

- With a network endpoint, each image Attachment's bytes and each Visual Search description cross the network unencrypted, readable by anyone on the path. The README says so.
- The add-on's settings form accepts the endpoint as before; the daemon is what checks it.
