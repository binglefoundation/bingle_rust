Bingle Protocol Spec
====================

# Overview

![Overview](bingle_overview.svg "Overview")

Bingle is a protocol for secure, decentralised, distributed messaging.

Each Bingle node has an identifier (an Algorand address, which is based on an ed25519 public key)
and is associated with a unique user generated `handle`.

Typically, a user will send a message to a handle, and will receive messages addressed to their own handle.
A Bingle API provides this functionality to an application on a device.

Nodes and handles are registered on the Algorand blockchain. This also provides a TLS compatible PKI to facilitate secure end to end encrypted messaging.

Where a node is able to get a reasonably persistent IP address (this is driven by the NAT implemntation of the node's internet connection), the node can receive messages directly using a DTLS endpoint.
The IP address is advertised in a distributed database, allowing a node to determine the endpoint for an id.
Where a node is unable to get a persistent IP address, it can use a relay (based on TURN) to receive traffic. In this case the relay endpoint is advertised.
The protocol is extensible to support other transports, potentially TOR.

Registering a user into Bingle requires a small fee, paid in Algo (this is in addition to Algo transaction costs).

Users can opt to run a regular or a relay node. The latter provides relay functionality and the distributed DB.
There is a financial incentive to operate a relay node - based on availabiliuty and reliability, operators will be credited Algo.

# Interactions

## Handle lookup

This is initiated by a Bingle API call `handleLookup(handle) => id`.

The prerequisite for this is that the node has been initialized.
It will lookup the `handle` in the Algorand blockchain and return the associated `id`.
If multiple entries exist, we want the *oldest* one. This is to ensure handle uniqueness.
(This version does not support changing a handle).
If no entry is found, we want to return NULL/Fail.

The handle is a text string with the following constraints:
- uppercase is treated as lowercase
- non-alphanumeric characters are ignored

e.g: `Fred123` => `fred123`
`James.Jones` => `jamesjones`
`james-jones` => `jamesjones`
`#user$100` => `user100`

The handle value is stored in the registered form and compared in the normalised form.

Steps for this are as follows:

- get or create a blockchain (Algorand) connection
- search the local state (using the indexer) for each account opted into the Bingle application
- filter this to entries where `Handle` equals the `handle` parameter
- return the oldest entries `id` based on `HandleTime`
- if no entry is found, return NULL/Fail

### Partial handle lookup

A prefix variant is provided by the Bingle API call
`handleLookupPartial(prefix) => (id, handle)`. It supports incremental / type-ahead handle
resolution, where the caller has only the start of a handle.

The `prefix` is normalised by the same handle matching rules (lowercase, alphanumeric only) and
matched against the *start* of each registered handle's normalised form, so `abc` matches a
registered `ab_cd`. As with the exact lookup, when several accounts match the *oldest* one (by
`HandleTime`) is chosen, preserving handle uniqueness.

On a match it returns the matching account's `id` together with the `handle` in its canonical
form — that is, exactly as written in the account's blockchain local state, not the normalised
form. If no registered handle starts with the prefix, it returns NULL/Fail.

## Outgoing message transfer

This implements six methods:

When we have the `id`, and don't need a response, use `sendMessageToId(userId, message, progressCallback) => boolean`

When we have a `handle`, and don't need a response, use `sendMessageToHandle(handle, message, progressCallback) => boolean`

When we have both the endpoint `NetworkSourceKey` and the `id` use `sendMessageToNetwork(networkSourceKey, userId, message, progressCallback) => boolean`

When we have the id and need a response, use `sendMessageToIdWithResponse(userId, message, progressCallback) => Response`

When we have a handle and need a response, use `sendMessageToHandleWithResponse(handle, message, progressCallback) => Response`

When we have both the endpoint `NetworkSourceKey` and the `id` and need a response, use `sendMessageToNetworkWithResponse(networkSourceKey, userId, message, progressCallback) => Response`

The prerequisite for this is that the node has been initialized.

Steps are as follows:

- if we have a handle, use `handleLookup` to get the `id` _(sendMessageToHandle/sendMessageToHandleWithResponse)_
- if we don't have a `NetworkSourceKey`, look it up as follows: _(sendMessageToHandle/sendMessageToId/sendMessageToHandleWithResponse/sendMessageToIdWithResponse)_
  - (see Distributed Database section below)
  - find our relay to use
  - send a `DdbQueryResolve` message to the relay with our `id`
  - await the `DdbQueryResponse` message with the endpoint details in the `advertRecord`
- if we have a direct DTLS endpoint, use it to send our message over DTLS
- if we have a relay endpoint, send the message as described in the Relay DTLS section below
- if we need a response, wait for this (see Incoming message transfer)

At each stage, call the progress callback with the current progress (if one has been provided).

For versions requiring a response, the response is a `Response` command object, (see command reference below).

## Incoming message transfer

This is initiated by a message being received by direct DTLS or relayed DTLS.

The DTLS layer will have validated the `id` of the message sender and decrypted the message.

If the message has a `tag`, it will be matched to the `responseTag` sent on the request. If matched, the requests wait will finish and it will return the response message.

Otherwise, if the message is not a `PlainTextMessage`, it will be passed to a handler selected by the type value.

For a `PlainTextMessage` an `onMessage` callback in the API will be used to notify message arrival.

### Direct DTLS

Direct DTLS uses an on-demand DTLS connection.

This is expected to decide dynamically whether to send as a client (when no connection already exists) or a server (when an inbound connection has been established).

The DTLS protocol uses the Algorand blockchain to facilitate a serverless PKI.

Each `id` is a registered Algorand address which is opted in to the Bingle DAPP.
The DTLS implementation MUST check that the `id` is opted in to the Bingle DAPP and has a `Handle` field in local storage.

The end-entity certificate has the `id` stored in the subject CN with a suffix of "." 
(e.g. \<address\>.). This minimal suffix is used because the 58-character Algorand address plus a standard URI suffix would exceed the 64-character limit for X.509 Common Name fields.

The CA certificate has the `id` in its OrganizationName (O) and is self-signed with the `id`'s Algorand (Ed25519) private key.
A peer MUST reject a certificate chain unless the CA has an O field, the O field equals the end-entity `id`,
and the CA's public key is the Ed25519 key that the `id` encodes. This ensures that only the owner of the `id` can issue its certificates.
A DTLS client MUST complete these checks before sending application data.
A send to an `id` MUST fail, and close the session, when the peer at the endpoint verifies as a different `id`.

Server and client certificates use the EC (NIST P-256) algorithm for signing, and the DTLS protocol uses ECDHE for key exchange.
They are signed by the CA private key. Their private keys are generated for each connection and deleted afterwards.

This process enables secure message delivery between DTLS endpoints with encryption and identity verification.

### Relay DTLS

Relay DTLS uses a relay server to establish a DTLS connection.
This uses the TURN protocol's encapsulation of UDP, but with a different setup process using Bingle messages.

The system of relay servers starts with the root relay servers. These have static IP addresses and are known to be reliable. The endpoints for these are available from the blockchain.

Other relay servers are provided by users and can have dynamic IP addresses (but must support full cone NAT or direct IP).

At initialization, a node obtains a list of relay servers and determines its preferred servers
(based on partition of the 32 bit Algorand address space by the number of relays).
When relay servers are added or removed, the epoch changes and the preferred servers are recalculated.

When at initialization or network change time, a node determines that it has not full cone or direct IP, it will use a relay server.

It then issues a `Listen` message to the preferred relay server. 
The relay endpoint is then advertised in the distributed database.

When a node wishes to send a message to a relayed node, it sends a `Call` message to the relay server.
This allocates a TURN channel.
The relay server then notifies the called node with a `RelayCalled` message containing the channel number.
The relay responds to the caller with a `RelayResponse` message containing the channel number to use.
DTLS UDP traffic can then be encapsulated in TURN `ChannelData` messages sent to the relay server.
Return traffic is encapsulated in the same way on the same channel.

Note that the TLS connection is above the TURN layer. This ensures that the relay server cannot introspect messages and that end-to-end encryption and identity are preserved.

## Initialisation and advertisement

Initialization involves the following steps, which are expanded below:

- establish a connection with an Algorand node (indexer and algod API).
- find our assigned relay servers
- determine the internet connection type and endpoint address if available
- if we have a direct connection:
  - advertise our direct endpoint to the distributed database
- if we have a restricted NAT or symmetric NAT connection:
  - issue a `Listen` message to the preferred relay server and wait for response
  - advertise our relay endpoint to the distributed database

We can now send messages to other nodes and receive incoming messages.

## Algorand node connection

In order to read and write on the Algorand blockchain, we need to establish a connection to a node.
This can be provided by a local node or an API provider. Typically, we will supply endpoint and access details to an Algorand API wrapper for our implementation language and platform.

## Finding relay servers

We start by finding the root relay servers. These are known to be reliable, have static IP addresses and have their ids and IP addresses listed on the blockchain.
The Bingle DAPP has local state for each root relay server. To find all root relay servers, use the indexer API to scan local state and extract entries where `RelayIP` is set.
Then, make a list of relays with their id (Algorand address) and `RelayIP` value.

We can then find our preferred root relay server as follows:
- if we have only one root relay server, use it
- otherwise:
  - sort the list of root relays by `id`
  - partition the list by the number of root relays
  - each partition will have a size of `2^32 / number_of_root_relays`
  - find the partition that contains our `id`. The index of this `pref_idx` will be the index of our root relay.

The alternate root relay server will be at `(pref_idx + 1) % number_of_root_relays`

We can then call `RelayCheck` on the prime server to check it is available, and if not try the alternate.

Now we can find other non-root relay servers by sending a `DdbGetRelaysStatus` to the root relay server.
This will return a `DdbRelaysStatusResponse` with a list of server ids for all relay servers.

Using the above partitioning algorithm on the full list of relay servers, we can obtain the `id` of the preferred relay server and the IP endpoint.

We can again use `RelayCheck` to check the relay is available, and if not try the alternate.

This provides us with the IP address and id of the preferred relay server.

### Root relay static endpoints on chain

A root relay started with `--static-ip <ip:port>` publishes its static endpoints in its local state on the Bingle DApp (decentralised application):

- IPv4: the compact `AdvertRecord` CSV (see [AdvertRecord compressed format](#advertrecord-compressed-format)) in `static_endpoint` / `static_endpoint_x`, written by `register_endpoint`.
- IPv6: with `--static-ip6 <ipv6-addr>`, a signed record of that address on the `--static-ip` port in `rsvd_l_b0`, written by `register_endpoint6` (#500; layout in `bingle_core/src/blockchain/relay_endpoint6.rs`). The address must be global unicast (`2000::/3`); `bingle_cli` refuses anything else. `scripts/docker_start.sh` passes the IPv6 address it detects, when it is global unicast and a `--static-ip` is passed.

Lifecycle (`bingle_core/src/blockchain/relay_endpoint_lifecycle.rs`):

- **Start:** the relay writes both records in one atomic transaction group, so discovery never sees one without the other. Without `--static-ip6`, a valid IPv6 record already on chain for the account (left by an earlier run that was killed) is cleared in the same group. If a group with an IPv6 call fails (for example, an app that does not have `register_endpoint6` yet), the relay retries with the IPv4 record alone, so it stays discoverable over IPv4.
- **Shutdown** (SIGINT or SIGTERM): each record is cleared only while it is still the one this process wrote, so a replacement task that has already registered newer records under the same account keeps them. The clears go in one group. If the on-chain state can't be read, the IPv4 record is cleared anyway (as before #500) and the IPv6 record is cleared if this process wrote one.
- **Migration:** `migrate_local` copies no static endpoint; a relay on the new app registers both records when it starts.

## Finding internet connection

This involves using STUN to determine which IP address and port an outgoing UDP packet is sent on, and then validating that this is the same for all other IP endpoints, not just the STUN server.

(Note, an implementation might allow for this to be bypassed and an IP address and port configured, for instance where we have a relay with a static IP connection).

For STUN, we will have configured a list of publicly available STUN servers.
We also have a filter such that when a STUN message (identified by the first byte of data being in the range 0 to 3) is received, we handle it as STUN rather than DTLS.
We send STUN requests out to each of our configured STUN servers in turn at a limited cadence, avoiding sending a request when one remains outstanding to the same server.
When we receive STUN responses, we extract the IP address and port from the response.
We can then analyse the set of responses and determine when we have more than one response and that they have returned the same endpoints (CONSISTENT)
or different endpoints (INCONSISTENT).

Inconsistent responses indicate that we have a symmetric or restricted cone NAT.

Consistent responses indicate that we *may* have a full cone NAT.

In the latter case, we need to validate this endpoint address and port using a triangular ping test.

We send a `RelayTriangleTest1` message to our selected relay server.
The relay responds with a `RelayTriangleTest1Response`.
If `noCornerNode` is true, it indicates that no corner node was available for the test and the receiver should assume restricted/symmetric NAT.
Otherwise, the relay will send a `RelayTriangleTest2` message to a peer relay server (the next one in the relay graph), with our `id` as `checkingId` and our endpoint as `checkingEndpoint`.
This server will then send us (`checkingId` at `checkingEndpoint`) a `RelayTriangleTest3` message.
Receipt of this indicates that we have a full cone NAT.

If we didn't receive this response in a reasonable interval, we can assume symmetric or restricted cone NAT.

Otherwise, we have full cone NAT and our endpoint address and port are valid.

The corner node must not be one the client's NAT may already admit: the relay skips any candidate whose endpoint shares an IP with an entry in `doNotUseEndpoints` (on any port), or, for Internet Protocol version 6 (IPv6), shares its /64 prefix, since hosts rotate privacy addresses within their /64.
An IPv4 packet opens no IPv6 firewall state. A dual-stack client sends its IPv6 test's `RelayTriangleTest1` over IPv4, so for an IPv6 `checkingEndpoint` whose test 1 arrived from an IPv4 source, the relay may be its own corner (#642): it sends `RelayTriangleTest3` itself, from its own IPv6 endpoint, when that address isn't excluded by `doNotUseEndpoints` as above, and answers as if a corner had been found. A single relay with an IPv6 endpoint can then test a dual-stack client. The IPv4 test always goes over IPv4, and its corner must still be another relay the client hasn't sent to over IPv4; a relay is never its own corner for it, nor for an IPv6 test sent over IPv6.
A relay's `endpoint6` counts as one of its endpoints for this check.

### IPv6 triangle test (#499)

The test runs per address family. Relays accept a `checkingEndpoint` that is a global IPv6 address (link-local, unique local, multicast and unspecified addresses are dropped, as are hostnames).
For an IPv6 `checkingEndpoint`, the relay picks only a corner that advertises a usable `endpoint6` in its advert record: advertising `endpoint6` is how a relay says it can send `RelayTriangleTest3` to an IPv6 address, so no separate capability field is needed. A root relay's `endpoint6` can also come from its signed IPv6 static endpoint record on chain (`rsvd_l_b0`, #500), which discovery reads and verifies beside its IPv4 record; that counts the same as the advert's, and is preferred when both are present.
If no such corner exists, the relay answers `noCornerNode` as for IPv4. The first relay need not have IPv6 itself; it forwards `RelayTriangleTest2` to the corner as usual.
On the client, behind the `ipv6_triangle_test` option (on by default since #587; `--no-ipv6-triangle-test` turns it off), the test is sent when the IPv6 STUN mapping is consistent (one server, or several in agreement), whether it is one of the host's own addresses or a NAT66 or prefix translator's (#643), and only to a relay that advertises `endpoint6`. When the IPv4 and IPv6 tests are both due, the IPv6 one is sent first. A `RelayTriangleTest3` that arrives over IPv6 makes IPv6 `Open` only when it carries the run's tag and comes from an address the client hasn't sent to (#694); a corner but no such test 3 by the deadline makes it `OpenFirewalled`; no response leaves it untested.

The relay copies the `tag` of `RelayTriangleTest1` into `RelayTriangleTest2` as `testTag`, and the corner, or the relay acting as its own corner, echoes it in `RelayTriangleTest3` as `testTag`. The name is kept apart from `tag`, which marks a request that expects a reply. An untagged test 3, or one tagged for another run, proves nothing. The sender check matches as the corner exclusion does (the same IP, or for IPv6 the same /64), against the addresses the client has sent to by the time test 3 arrives, not when test 1 went out. In the 0.4.3 device run a relay acted as its own corner for a client that then registered with it over IPv6 before test 3 arrived: that registration let test 3 through the firewall.

So a client that may register with the relay over IPv6 during the test (with `best_ip_family` on, or reaching relays over IPv6) also lists that relay's own IPv6 endpoint in the IPv6 test's `doNotUseEndpoints`. The relay then can't be its own corner: it picks another relay with `endpoint6` the client hasn't sent to, or answers `noCornerNode`, which leaves IPv6 untested. Otherwise, with the sender check, a relay acting as its own corner would fail the test on every network, open ones included.

#### Publishing `endpoint6`

A client publishes `endpoint6` in its advert only after its IPv6 triangle test succeeds, the IPv6 counterpart of registering a direct IPv4 endpoint only for a full cone NAT. It is independent of IPv4: a client can publish `endpoint6` while it is relayed over IPv4.

- **Publish:** when IPv6 becomes `Open`, the client re-signs its current advert (the same direct-endpoint or relay registration) with `endpoint6` set to the IPv6 mapping that was tested, and upserts it to a relay. A client that has no advert yet carries `endpoint6` in its first one.
- **Withdraw:** when that address is no longer reachable unsolicited (a later test fails, the IPv6 mapping changes, as when a privacy address rotates or the network changes, or IPv6 is lost), the client re-signs the advert without `endpoint6`. A new mapping is published again once its own test passes.
- **No change, no advert:** nothing is re-signed when the address to publish hasn't changed. Every advert the client makes afterwards, including each refresh, carries the current `endpoint6`, so a re-publish that failed is retried by the next refresh.
- **Ordering:** each re-signed advert is a new advert with a fresh `date` (see [Advert dates, ordering and expiry](#advert-dates-ordering-and-expiry-434)). Every date a node signs is later than the previous one (see **Strictly increasing dates** below), so a withdraw always orders after the publish it replaces. The client makes its adverts one at a time, reading the `endpoint6` to carry and dating the advert under one lock, so the latest-dated advert carries the latest `endpoint6`.
- **Global unicast only:** the client never publishes a link-local (`fe80::/10`), unique local (`fc00::/7`), multicast, IPv4-mapped, unspecified or loopback address. A receiver uses `endpoint6` only when it is global unicast (loopback is also accepted, for the loopback test topologies). A relay stores and re-serves a record whatever its `endpoint6` holds, since the signature covers the field.
- **Relays:** a relay's own advert never carries `endpoint6` from this path; a relay publishes its IPv6 endpoint on chain (#500).
- **On by default:** `ipv6_triangle_test` is on unless the app sets it to `false` or the command-line interface (CLI) passes `--no-ipv6-triangle-test` (#587). With it off, a client never publishes `endpoint6`.

## Advertising endpoints

Once we have a relay or direct endpoint, we can advertise it to the distributed database.

This involves populating an `AdvertRecord` with the `id` and `NetworkSourceKey` 
and sending a `DdbUpsertResolve` message containing this to our preferred relay server.

## Registration

Registration involves creating a new `id`, registering it with the Algorand blockchain (by funding that address) and opting into the Bingle DAPP.
The app will need to receive funding of the Bingle fee in Bingle$.

Once this is done, any data signed with the `id` can be regarded as coming from the creator user (or anyone with their private key).

## Local storage migration

When the dapp is redeployed as a new application, each user's per-account local state
(`Handle`/`HandleTime`, `allow_static`, `allow_relay`, `static_endpoint`/`static_endpoint_x`)
is carried over from the old app to the new one. Because Algorand only lets an application write
the local state of accounts that have opted into it, migration is **user-signed**: it runs from
the user's own account, not an admin.

On start, once the keypair is active but the account is not yet registered on the configured
app, the node attempts a one-time migration before treating the account as a fresh install:

- It reads the new app's accepted-ancestor lineage (the `AncestorApps` global, a creator-blessed
  list of source app ids that the app's `migrate_local` will copy from).
- It checks its own local state on each ancestor and, if it finds an app where it holds data,
  opts into the new app and calls `migrate_local` against that ancestor — migrating directly in a
  single hop even when the account is several versions behind the immediate predecessor.
- The step is idempotent: it does nothing when the account already holds a `Handle` on the new
  app, or when it has no data on any ancestor (a genuinely fresh install). Failures are
  best-effort and do not block start.

The creator builds the lineage with `set_predecessor_app`, which records the immediate
predecessor plus that predecessor's own accumulated lineage (bridging apps deployed with the
older single-predecessor contract via their legacy `PredecessorApp` pointer). See
[dapp_endpoints.md](dapp_endpoints.md) for the on-chain methods and
[migrate_local_storage.md](migrate_local_storage.md) for the full design.

## Superseding an app

When the dapp is replaced, old clients whose configured `app_id` still points at the retired
app must be forced to upgrade. The creator marks the old app superseded by calling
`set_successor_app` on it, pointing at the replacement; this records a `SuccessorApp` pointer
(the forward-pointing mirror of the migration lineage).

On start the node reads its configured app's `SuccessorApp`. When it is set, the node reports the
keypair status as `UPGRADE_REQUIRED` and does **not** start — it neither migrates nor connects,
so the UI prompts the user to update the app instead of failing silently. As an on-chain backstop
the retired app also hard-rejects its user-facing state-changing methods (`register`,
`buy_bingle`, `sell_bingle`, `register_endpoint`), so a stale client cannot transact against it.
Admin winddown and the `migrate_*` methods stay callable, so users who then upgrade still migrate
their local state out of the superseded app via the lineage above.

Interim limitations: only apps built with this contract carry a `SuccessorApp` pointer, so an
already-deployed old app cannot be flagged — protection applies from the next replacement onward.
See [block_old_app.md](block_old_app.md) for the full design.

## Network change detection

A network change can be detected by continually verifying STUN responses and validating that either the responses are inconsistent or the IP address and port have changed.

In addition, many platforms have an API to detect network change events.

On network change, the process is similar to initialization.

- find our assigned relay servers
- determine the internet connection type and endpoint address if available
- if we have a direct connection:
  - advertise our direct endpoint to the distributed database
- if we have a restricted NAT or symmetric NAT connection:
  - issue a `Listen` message to the preferred relay server and wait for response
  - advertise our relay endpoint to the distributed database

## Distributed database change detection

When the available relays change, the distributed database `epochId` will increment (see below),
and our preferred relay server will alter.

This can be notified by an unsolicited `DdbRelaysStatusResponse` message from our relay server.

This will contain the updated list of server ids for all relay servers.

Using the above partitioning algorithm on the full list of relay servers, we can obtain the `id` of the preferred relay server and the IP endpoint.

We can again use `RelayCheck` to check the relay is available, and if not try the alternate.

This provides us with the IP address and id of our new preferred relay server.

## Distributed database

The distributed database is a key-value store that is used to map ids to endpoints.

The store is replicated across multiple relay nodes. 
At least two of these nodes will be root relays, who have their endpoint recorded on the blockchain, as described in "Finding relay servers".
To ensure root relay availabvility becoming a root relay is controlled centrally by a command to the Bingle DAPP - this is done for relays that run in a high reliability hardware and network environment.

Regular relay nodes can register themselves with the distributed database, which extends the relay network.
They are expected to process incoming messages promptly and notify any shutdown.
Complying with this results in the root relay operator being credited a fee in the Bingle asset according to their uptime.

### Deterministic Network (NetDet)

The distributed database is implemented as a deterministic network of nodes (NetDet).
The connectivity between nodes is a function of the node's index (id) and a global parameter `treeOrder`.
Given the pair (`numberNodes`, `treeOrder`) the generated graph is unique and reproducible.

High-level structure:
- Two directed trees (an upper and a lower) share a common root through a bidirectional link between their roots.
- An intermediate “middle row” connects corresponding leaves of the upper and lower trees.
- Each node has at most one "up" edge (to its parent) and zero or more "down" edges (to its children). The total out-degree per node (counting the up edge as degree 1 when present) stays within 1..`treeOrder + 1` but, by construction, nodes are created to target ≤ `treeOrder` down edges in the trees and 1 up edge.

Terminology:
- `numberNodes` (N): total nodes in the graph.
- `treeOrder` (b): branching factor per tree level (capacity grows geometrically by b^level).
- `depth` (d): chosen tree depth required to accommodate half the nodes on each side plus the middle row.
- Node indices are 0..N-1, increasing through the upper tree and middle row, and decreasing through the lower tree.

Graph construction (fill):

1. Edge cases.
   - If N = 1: create a single root node (index 0) with no up edge and no children.
2. Determine depth.
   - Define sumPower(n) = (1 - b^n) / (1 - b) for integer n ≥ 0.
   - Let treeDepthCandidate = floor( invSumPower( N/2 ) ), where invSumPower(s) = log_b(1 + s·b - s).
   - Compute middleRowCapacity = b^treeDepthCandidate and middleNodes = N - 2·sumPower(treeDepthCandidate).
   - If middleNodes > middleRowCapacity, set d = treeDepthCandidate + 1; else d = treeDepthCandidate. This ensures the middle row can be accommodated.
3. Build the upper tree (indices ascending from 0).
   - Start with n = 0. Level 0 contains only the root (index 0).
   - For level `row` (0-based) the capacity is ceil(b^row).
   - For each new node in a level (except the root), choose its parent index `upIdx = floor( currentRowSize · prevRowSize / rowCapacity )` to evenly distribute children across the previous level. Add the node as a child (`down`) of that parent and set its `up` pointer accordingly.
   - Continue until `d` levels are created. Track the last level nodes as `lastTop`. Let `outerNodes = n` (the count of nodes created in the upper tree).
4. Build the lower tree (indices descending from N-1).
   - Reset `n = N-1`. Level 0 for the lower tree contains the lower root, whose `up` edge points to the upper root and vice‑versa (creating a bidirectional link between roots).
   - Subsequent levels are built similarly to the upper tree, using descending indices for new nodes, evenly distributing children across the previous level using the same `upIdx` formula.
   - Track the last level nodes as `lastBottom`.
5. Validate middle row capacity.
   - Compute `middleRowCapacity = b^d` and `middleNodes = N - 2·outerNodes`.
   - If `middleNodes > middleRowCapacity`, construction fails (graph cannot fit the requested N with the given b and d). In this failure case the structure is cleared.
6. Build the middle row (if capacity allows).
   - For each middle node index `n = outerNodes + idx` where `idx` in [0, middleNodes):
     - Map it to a pair of leaf parents using `outerNodeIndex = floor( idx · lastBottom.size / middleRowCapacity )`.
     - Create the node with `up = lastTop[outerNodeIndex]` and an initial single `down` child `lastBottom[outerNodeIndex]`.
     - Add reciprocal down links from both the selected top and bottom leaves to this new middle node (so both leaves have a down edge to the middle node, and the middle node has its up set to the top leaf and a down to the bottom leaf).
7. Ensure leaf connectivity symmetry.
   - For each bottom leaf `bottomNode` that received no middle node in step 6, connect it directly to the corresponding top leaf: add a down edge from `bottomNode` to `lastTop[idx]` and also a down edge from `lastTop[idx]` to `bottomNode` (creating a bidirectional connection between the corresponding leaves when no middle node occupies that slot).

Depth computation (requiredDepth):

- Function `requiredDepth()` mirrors step 2: it computes the minimal d such that the middle row capacity (b^d) can accommodate the remaining nodes after placing two trees of depth d. It returns d or d+1 depending on the middle row overflow.

Flood fill routing (flood):

- Purpose: Given a start node S and a target node T (referred to as `forNode` in the Kotlin), compute the next hop set from node S for a one-to-all, de-duplicated flood originating at T. This allows any node to forward a flood message exactly once to each neighbor that has not yet been seen, guaranteeing eventual delivery to all nodes without duplicates.
- API: `flood(start, forNode) -> Set<Int>` returns the set of neighbor indices that the current node (at index `start`) should forward to for a flood initiated by `forNode`.
- Mechanics:
  1. Maintain a `seen` set. Mark `start` as seen upon entry to `floodFrom`.
  2. Compute `nextNodes = unseenNeighbours(seen, start)` where unseenNeighbours returns the `up` neighbor (if any) and all `down` neighbors, filtered to those not already in `seen`.
  3. If `start == forNode`, return `nextNodes` — the initiator forwards to all its neighbors.
  4. Otherwise, forward recursively: from `start`, select all `toFill = nextNodes` (still unseen), mark them seen, and recursively union the results of `floodFrom` on each. The returned set from the top call is the next-hop set for node `start` given the flood originated at `forNode`.
- Correctness intuition:
  - Because each node forwards only to neighbors it has not yet seen in the current flood and marks forwarded neighbors as seen, each edge is traversed at most once per direction, eliminating duplicate deliveries.
  - The structure is connected (either via the middle row or direct leaf pairing), guaranteeing reachability of all nodes from any starting node.

Complexity:

- Graph construction: O(N) time and O(N) space; each node is created once and added to adjacency lists with O(1) work.
- Flood forwarding decision at a given node: O(degree(node)) to compute unseen neighbors. A full flood from a source propagates over O(E) total operations where E is the number of edges (linear in N for fixed `treeOrder`).

Edge cases and failure conditions:

- N = 1: Single node with no edges.
- If the requested (`numberNodes`, `treeOrder`) implies more middle nodes than capacity (`middleNodes > b^d`) after building depth d trees, the build fails; the structure is cleared and marked failed.

Observability helpers (from the Kotlin reference):

- `toString()` lists nodes in order with compact edge summaries.
- `meanEdges()` and `varianceEdges()` compute average node degree and its variance (counting the up edge as part of degree). When construction fails, mean returns null and variance returns +∞.

Notes on determinism:

- Parent selection during tree building uses only simple integer arithmetic on current sizes and capacities, making the mapping independent of runtime ordering or randomization. Given identical N and b the resulting adjacency is exactly reproducible across runs and platforms.

## Distributed database relay node initialization

On startup and after the regular initialization process has completed, we know our network endpoint (this may be from configuration rather than dtermined by STUN) which must allow direct connection.

If a search for relays finds no peers, then we are the first relay in the network. 
In this case, it is required that we are a root relay. If not, this is a fatal "No Network Yet" error.
We proceed to initialize a single node network (see NetDet) and are then able to process upsert, delete and lookup requests.

If we have one or more relay peers, we can find our preferred peer relay. 
Having this, we can then start initializing by sending a "DdbInitResolve" message and waiting for a response.

The peer relay will respond to this message by taking a snapshot of the database and sending a "DdbInitResponse" message with the number of database records, 
When any update messages ("DdbUpsertResolve" or "DdbDeleteResolve") are received, these are rippled to the new peer. 
For each record in the the peer relay will send a "DdbDumpResolve" message to the new peer.

We (the new relay) process the "DdbDumpResolve" messages by adding the record to the key/value store until all records have been processed.
Any "DdbUpsertResolve" or "DdbDeleteResolve" messages that are received at this time are queued, and then processed sequentially once we have a copy of the database snapshot.
This ensures that we synchronise to the same state as the peer relay.

The final step is to send a "DdbSignon" message to the peer relay. This will result in a "DdbSignonResponse" return which will be awaited by the new relay.
The peer relay will increment the epoch number, indicating a new configuration.
The message ripples onward to all configured nodes in the graph who will process it likewise.
The peer relay follows this with a "DdbRelaysStatusResponse" message containing the new epoch number, which is sent to its peer and rippled to all nodes, notifying them of the new relay graph configuration.

The new relay is now initialized and live, it shoud expect to receive requests from selected peers.

When a relay leaves the network in an orderly shutdown, it performs the reverse operation by
sending a "DdbSignoff" message to its peer relay (the counterpart to "DdbSignon"). The peer
validates that the sender is a permissioned relay, that the signing-off `startId` matches a
record it holds, and that the message arrived from the endpoint registered for that node. It
then removes the relay and ripples the "DdbSignoff" onward to all configured nodes in the graph.
As with signon, this alters the relay graph configuration and increments the epoch number.

## Advert dates, ordering and expiry (#434)

Each advert record carries a signed `date`: the UTC time the node made it, in RFC 3339 form to the millisecond (for example `2026-12-01T12:00:00.250Z`), so two adverts made within the same second still order.
A node dates every advert it signs, including each refresh, which it repeats every third of the advert time to live (TTL, default 10 minutes).

**Strictly increasing dates (#583):** the dates a node signs are strictly increasing. Each advert is dated the later of the node's clock and the last date it signed plus 1 millisecond, so two adverts made in the same millisecond get different dates, and an advert made after the clock steps back (for example when NTP corrects a clock that ran fast) is still dated after the previous one, which relays would otherwise refuse until the clock caught up. One date source, in memory, is shared by the node's DDB client (`register_ip`, `register_relay`) and a relay's self-advert after a DDB load. The node logs at info when its clock is behind the last date it signed, with by how much. A restarted node starts again from its clock.

A relay applies these rules to every upsert, direct or rippled, after checking the signature, and to records loaded from a peer:

- **Clock skew:** nodes' clocks may differ by up to `ADVERT_CLOCK_SKEW`, 5 minutes.
- **Future dates:** a record dated more than the skew ahead of the relay's clock is rejected.
- **Expired client adverts:** a client advert dated longer ago than the TTL plus the skew is rejected. Relay adverts are exempt, since they don't expire.
- **Ordering:** a record dated earlier than the record stored for the same id is rejected. A record with the same date and the same content is a no-op and is not rippled again; one with the same date and different content replaces the stored one.
- **Expiry:** a client advert is live until the TTL has passed since the relay received it, or the TTL plus the skew has passed since its `date`, whichever comes first. Relay adverts and the relay's own advert never expire.
- **Tombstones:** a "DdbDeleteResolve" or "DdbSignoff" leaves a tombstone for one TTL. An upsert for that id is rejected while the tombstone lasts if it is dated no later than the record that was deleted or, when no dated record was deleted, earlier than the delete time less the skew. Removing a relay locally, as when its on-chain permission is withdrawn, leaves no tombstone.
- **Refusals:** a relay that refuses a direct upsert still answers with a "DdbUpdateResponse", whose `text` is `rejected: ` followed by the reason. A refused record is not rippled. The node logs the refusal and carries on, trying again at its next refresh.
- **Static endpoints:** a static endpoint record read from the chain is used only if its signature verifies and its date is RFC 3339. Its age doesn't matter. One dated more than the skew ahead is logged but still used, since a node whose clock is behind would otherwise find no relay.

Records made before these rules carry the legacy date `1970-01-01T00:00:00Z`.
`bingle_cli run` accepts them by default, logs each one, and expires them by receipt time only, without ordering or tombstones.
Every supported app now dates its adverts, so the deployed relays reject them: `scripts/docker_start.sh` starts a relay with `--reject-legacy-advert-dates` (`StartOptions::reject_legacy_advert_dates`), unless `ACCEPT_LEGACY_ADVERT_DATES=1` is set (#585).

## Relay Coordination (Distributed Mutex)

To coordinate relay initialization and other cluster-wide operations, relays use a distributed mutex implementation based on Lamport timestamps.
Messages used for this include `MutexRequest`, `MutexResponse`, and `MutexRelease`.
These messages are in the `mutex` app namespace.

# Distributed database requests

All requests must be validated as coming from the correct id (using the DTLS certificate).
When a request is from the original node the id should be validated as appropriate to our relay (based on the index of our relay and the partitioning algorithm).
Requests should be forwarded to the peer relay which will it turn ripple them through the network.

A "DdbQueryResolve" message is sent to the peer relay to query the database.
The peer relay responds with a "DdbQueryResponse" message containing the requested record.

A "DdbUpsertResolve" message is sent to the peer relay to update the database. The record being updated should match the source IP of the request.
The peer relay responds with a "DdbUpsertResponse" message containing the updated record.

A "DdbDeleteResolve" message is sent to the peer relay to delete a record from the database.
The peer relay responds with a "DdbDeleteResponse" message.

# API Message Format

Messages are polymorphic based on the pair of fields `app` and `type`:
- When both `app` and `type` are present and non-null, the message is a typed message and
  its specific class is determined by the values of (`app`, `type`).
- When `app` and `type` are null or not present, the message is a plain text message with a single
  string field `text`.

All messages carry a `cipher_suite` field (nullable string) indicating the cipher suite
that was in use on the connection when the message was received. This field is derived by
the receiving client from the connection and is not transmitted on the wire.

Beside it, `protocol_version` (`DTLSv1.2` or `DTLSv1.3`) and `key_exchange_group` (such as the
post-quantum `X25519MLKEM768`, or the classical `X25519`) report the session's DTLS version and key
exchange group. The receiving engine sets all three from the session the message arrived on and
removes any value the sender put in them. A relayed message's session runs above the TURN layer,
between the two nodes, so these fields describe the whole path, not only the hop from the relay.

The sender's copy of a sent message carries the same three fields (issue #295), from the session
that delivered it, read as the send completes; so both ends report the same session. A message
handed to a Mailbox instead reports the sealed envelope's suite and no version or group, and a
pending or failed send reports none.

Notes on modeling:
- OpenAPI 3.0 only supports a single-field discriminator, so we model the (`app`, `type`) based
  polymorphism with `oneOf` and schema constraints. Specific typed messages can be defined by
  constraining `app` and `type` with single-value enums in composed schemas.

## Relay Failure Reporting

When a node detects that a relay has failed (e.g. because all retries were exhausted when
trying to send to it), it initiates a failure-report round to gather consensus from its peers.
The round uses four message types under `app: "reportFail"`:

### 1. RelayReportFailed
The detecting node broadcasts a `RelayReportFailed` message to its directly connected peers.
This message identifies the failed relay (`failed_relay_id`), the category of failure
(`fail_type`), and the timestamp at which the failure was observed.

A client reports the relays it couldn't use while selecting one, to the relay it selected.
`fail_type` says why: `timeout` (sent, no answer in time), `send_failed` (the send failed),
`not_available` (answered, but not as Available) or `bad_status` (answered with an unusable
status). A relay the client never tried, because its own send backoff refused the probe (the
`SendBackoff` send failure), isn't reported. Older clients send `send_rejected` for every case. The receiving relay checks the
reported relay itself whatever the `fail_type`, and logs the `fail_type` of each report.

### 2. ReportFailedRipple
Each peer that receives a `RelayReportFailed` (or a forwarded `ReportFailedRipple`) casts
its own vote — confirming or disputing the failure — signs across
`(failed_relay_id, fail_type, timestamp)`, and appends its `FailVote` to the appropriate
list (`confirmations` or `disputes`). It then forwards the accumulated message as a
`ReportFailedRipple` to the remaining peers it needs to contact.

### 3. ReportFailedRippleResponse
When a node completes processing a `ReportFailedRipple` (i.e. it has added its own vote),
it sends a `ReportFailedRippleResponse` back to the node that sent the ripple. This response
contains the same accumulated `confirmations` and `disputes` with the responding node's own
`FailVote` added. The originator (or intermediate node) merges these responses to build the
complete vote tally.

### 4. ReportFailedComplete
Once the originating node has received responses from all peers and the vote tally is final,
it broadcasts a `ReportFailedComplete` to all peers. This message carries the definitive
`confirmations` and `disputes` lists and signals that the failure-report round is closed.

### FailVote
Both `confirmations` and `disputes` lists contain `FailVote` objects:
- `confirming_id` — Algorand address of the voting node.
- `signature` — ed25519 signature of the voting node across `(failed_relay_id, fail_type, timestamp)`.

Nodes that agree the relay failed add their `FailVote` to `confirmations`; nodes that
disagree add theirs to `disputes`. Any node processing a `ReportFailedComplete` can verify
every vote by checking the corresponding signature.

### Current handling
The voting round is not implemented yet. Today a relay that receives a `RelayReportFailed`
checks the reported relay with one `DdbGetRelaysStatus`. If that fails, it marks the relay
suspect and sends one `ReportFailedRipple` to its peer relays, which mark it suspect too.

- A suspect relay stays in the relay set, so ripples to it resume as soon as it is reachable.
  A relay whose on-chain `allow_relay` is withdrawn is removed instead.
- A suspect relay is re-checked with `DdbGetRelaysStatus` after 30 seconds, then with a
  doubling wait of up to 10 minutes. It stops being suspect when a check finds it Available, or
  when any authenticated message arrives from it.
- A report for a relay that is already suspect is not rippled again.
- Each relay permission refresh also puts back any relay that discovery lists, the chain
  allows, and the relay set lacks.

# Message reference

Polymorphism is based on the pair (app, type). If those fields are absent or null, the message is plain text with field text.

## DdbMessage

Distributed Database (DDB) messages where `app` is "ddb" and `type` selects the
specific command.
Messages are sent to a relay node and may have a response.
The DDB involves one or more relay nodes, which, when operational, have identical copies of the database.
Each client node has one relay node they access - this is algorithmically determined based on their id.
Search messages `DdbQueryResolve` are executed in the relay node.
Upserts and deletes are passed through each node (in an algorithmically determined graph).
New relay nodes are initialized, receive a copy of the DB and are then added.
A relay signs on with `DdbSignon` once initialized and signs off with `DdbSignoff` when it
leaves the network in an orderly shutdown.
This causes the epoch number to be incremented, indicating a new configuration - this also happens when a relay is removed.

!include ../generated/message_reference.md

# Algorithm identifiers

Signed and encrypted formats name their algorithms with identifiers from one registry, or carry a version that fixes them; an unknown identifier is an error, never a guess. Signatures on Bingle records are checked against the signing address, so a rekeyed address verifies with its authorised key. See [algorithm_ids.md](algorithm_ids.md) for the registry and the rules.

Old formats are retired quickly. When a format is replaced, a node that has the replacement stops initiating with the old format 30 days after the replacement went live in both app stores, and stops accepting it 60 days after; upgrading always fixes an old client. See [deprecation_policy.md](deprecation_policy.md).

# Blockchain interface

Bingle uses a DAPP and asset (BINGLE$) on the Algorand blockchain to provide a PKI, user identification by handle, root relay IP lookup, fee collection and relay payment.

The DAPP has the following functions:

# Buy Bingle

Requires opt in to the asset.
Requires payment of the current Bingle$ price.
Credits 1 Bingle to the sender.

# Sell Bingle

Requires opt in to the asset.
Takes an argument of the amount of BINGLE$ to sell, which must be held.
Credits the Bingle$ price * amount sold in Algorand to the sender.

# Register

Requires opt in to the asset and the app. Requires a one time payment of 1 Bingle$ (a fixed fee, not the current Bingle$ price).
Takes an argument of the handle to register and creates a new account with that handle.
The handle is stored in local storage under the key `Handle` and with `HandleTime` set to Global.latest_timestamp()
(Only the *oldest* handle is used. Further entries will be ignored in lookup. The caller needs to ensure the handle is unique).

# AdvertRecord compressed format

To minimize storage overhead in the Algorand blockchain local state, 
AdvertRecord data stored in the static_endpoint key is serialized using a compressed CSV format. 
This format omits the id field (as it is implied by the account address holding the local state) and uses a fixed-order, comma-separated representation for the remaining fields.

#### CSV Field Order

The fields are serialized in the following order:
1.  `endpoint`: The network endpoint in `host:port` format.
2.  `am_relay`: Boolean indicating relay capability (`T` for true, `F` for false).
3.  `relay_id`: Optional identifier (Algorand address) of the relay used by the node.
4.  `relay_sig`: Optional Base64-encoded signature from the relay.
5.  `date`: The record timestamp in RFC 3339 format.
6.  `sig`: The Base64-encoded signature of the record by the node.

#### Serialization Rules
-   Fields are delimited by a single comma (`,`).
-   Boolean values are represented as `T` for `true` and `F` for `false`.
-   Optional fields (`endpoint`, `relay_id`, `relay_sig`, `sig`) that are `None` are represented as empty strings.
-   The `id` field is never included in the CSV string.

