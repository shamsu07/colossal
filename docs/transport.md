# Node and client authentication

Use `colossal node DIR ID DEPTH NODES --tls TLS_DIR AGENT...` on every node.
Place `--tls` before the optional endpoint files. In Rust, use
`Node::serve_tls(worker, gateways, dir)` and `Client::with_tls(cluster, dir)`.

Every connection uses mutual TLS 1.3, including connections between nodes.
Each side validates the certificate against the configured CA and checks the
leaf certificate against its local allowlist. The sender checks the destination
node's DNS name and pin before sending application data. There is no fallback.

## Provisioning

Use a dedicated CA for each cluster. Issue a separate key pair and a directly
signed certificate to each node and client. Node 1 needs the DNS subject
alternative name `node-1.colossal`, even when dialing an IP address. Replace 1
with each node's decimal ID. Node certificates need server and client
authentication usages. Client certificates need client authentication.

Give each process its own protected directory, outside the data directory.
Keep the CA signing key offline. Install only the local private key, readable
by the process owner alone.

| File | Contents |
|---|---|
| `ca.pem` | The cluster CA certificate |
| `cert.pem` | This process's leaf certificate |
| `key.pem` | Matching unencrypted PEM private key |
| `identities` | One whitespace-separated binding per line |
| Files named in `identities` | Public leaf certificates in this directory |

For example, a three-node cluster with two client principals and an operator in tenant 7
can use this allowlist.

```text
node 1 node-1.pem
node 2 node-2.pem
node 3 node-3.pem
client 10 7 warehouse.pem
client 11 7 support.pem
operator 12 7 on-call.pem
```

The client and operator fields are the principal ID, tenant ID and certificate filename.
Clients and operators share one set of IDs, and an operator's certificate is issued like a client's.
All nodes must have the same bindings. Each client or operator needs the node bindings and
its own binding. Include the local certificate in the allowlist. Its filename
can be `cert.pem`. Duplicate certificates, repeated principal IDs and missing
nodes fail startup. A CA-issued certificate without a pin cannot send requests.

## Authority and retries

- A peer can deliver mail, Raft messages and the answers to calls it
  [sent once](semantics.md#providers-that-would-act-twice). The sender ID on a Raft message
  must match the TLS peer. A peer cannot issue client commands. Nodes remain
  trusted with all replicated state.
- A client can send to and read any registered agent of its tenant. Both
  endpoints of a grant must belong to that tenant. Unknown and out-of-scope
  agents return the same denial. No per-agent roles are enforced.
- An operator can list and [settle](semantics.md#providers-that-would-act-twice) the calls of its
  tenant's agents, and nothing else. A client can do neither. The journal keeps the principal ID of
  the operator who settled a call, so give each person their own.
- The node derives each logged retry key from the principal number, tenant
  number and caller's request ID. A retry on another connection, or after a
  certificate rotation, retains the key within the normal retry window.
  Never recycle principal numbers. Resolve outstanding plaintext requests
  before switching modes because their historical keys have no principal.
- A client that hears nothing from a node for two seconds, during the handshake
  or [after a request](semantics.md#network-and-retries), tries the next node.

Configuration is read at startup. For a rotation or revocation, stop the
cluster, replace the bindings consistently, restart the nodes and reconnect
clients. A changed file alone does not revoke a live connection. There is no
online revocation check.

## Development and test

Without TLS, every address must be loopback. **Every local process is trusted**
in this mode, including for peer operations. Use TLS on shared hosts.
Embedded callers of `Node::receive` supply trusted, already authorized requests.

`cargo test --locked auth::` uses the OpenSSL command-line tool to
generate a disposable CA, keys and certificates under the test directory.
It runs a three-process cluster on loopback, checks authorization and pinning,
and verifies retries across reconnects and independent client principals.
