# aria-sip fixtures

## Where each fixture comes from

`asterisk-captured/` holds the first **captures**: messages Asterisk 20.6 really sent to
`regular-voice` in the V7 interop run (`scripts/voice-interop-asterisk.sh`), verbatim but
for the values that name that run's dialog (templated). Every other fixture is still
**hand-written** in the dialect of the system named, from that system's own code or
documented behaviour, and says so in its header comment. FreeSWITCH and Aria captures are
still to come (Aria is pending aria-cloud-pbx PR #286).

### What the capture changed (V7)

- **A bug, fixed:** Asterisk refused every REFER from the agent with `400 Missing Contact
  header`. A REFER can establish a dialog usage, so RFC 3261 §8.1.1.8 requires a Contact;
  the hand-written fixtures had no PBX that checked. The agent's REFER now carries its
  Contact, and `aria/blind-transfer.out` and `asterisk/register-attended-transfer.out`
  were re-blessed: each gains exactly that one `Contact:` line.
- **Dialect the hand-written Asterisk fixtures got wrong or missed** (they are kept, and
  still pass): `algorithm=MD5` is upper case; the 401's `To` tag is the request's
  branch; Asterisk's own `Via` carries `;alias`; with `rewrite_contact=yes` the
  Request-URI is the agent's Contact user at the connection's source address with
  `transport=TLS`; `Supported` adds `histinfo`; SDP has `a=maxptime:140` and a single
  `AES_CM_128_HMAC_SHA1_80` crypto line; NOTIFY sipfrag goes 100 then 200, with no 180;
  `Content-Length` is padded to a fixed width (`Content-Length:   316`).
- The runner's `recv tls` now stands for the agent's own verified TLS connection (it
  used to be an unverified peer, which a TLS account rightly ignores).

| Fixture | Dialect source |
| --- | --- |
| `aria/register-call-result.sip` | `aria-sip-stack` `builder.rs` `build_401_challenge` / `digest_auth::build_challenge` (MD5, `qop="auth"`, no opaque, `Server: Aria PBX`); the INVITE carries voice plan §3.6's `X-Aria-Call-Id`, `X-Aria-Flow-Vars`, `X-Aria-Caller-Lookup` and a `Diversion`. |
| `aria/blind-transfer.sip` | REFER handled by `aria-call-ctrl`'s transfer: 202, then NOTIFY `message/sipfrag` 180 and 200 with `Subscription-State: terminated`. |
| `aria/attended-transfer.sip` | aria-cloud-pbx #292 (`c6157d7`, `837cc07`): the consult call is the agent's own, inside the tenant, challenged with 407 in the registrar's realm; REFER with `Replaces` naming the consult dialog by both tags, `Referred-By` the agent's own AOR; 202, NOTIFY 200. Aria's shipped NOTIFY carries two `Content-Length` headers (its builder adds one to the caller's); this fixture has one, which is what Aria must send. Digest checked with Python's `hashlib`. |
| `asterisk-captured/tls-register-call-refer.sip` | **Captured** from Asterisk 20.6 (`chan_pjsip`, TLS, SDES, `rewrite_contact=yes`) by the V7 interop run: the REGISTER challenge and 200, an incoming SRTP call, a blind REFER answered 202, NOTIFY sipfrag 100 and 200, and the BYE's 200. The digest response was checked with Python's `hashlib`. |
| `asterisk/register-attended-transfer.sip` | Asterisk 20 `chan_pjsip`: `WWW-Authenticate` with `opaque` and lowercase `algorithm=md5`, `Via` with `rport` before `branch` and `z9hG4bKPj` branches, `Supported: 100rel, timer, replaces, norefersub`, `Session-Expires: 1800`, `Content-Length:  0` (two spaces, as PJSIP writes it). |
| `asterisk/cancel-and-qualify.sip` | PJSIP qualify OPTIONS, a CANCEL before answer, and an INVITE to an unknown user. |
| `freeswitch/register-timer-dtmf-hold.sip` | FreeSWITCH 1.10 `mod_sofia`: the profile IP as the realm, `Session-Expires: 120;refresher=uac`, `Min-SE: 120`, `Remote-Party-ID`, `application/dtmf-relay` INFO, a `sendonly` hold re-INVITE. |
| `freeswitch/proxy-auth-consult.sip` | sofia `auth-calls`: 407 `Proxy-Authenticate` on an outgoing INVITE, `Record-Route` with `;lr`, `Session-Expires: 1800;refresher=uas`. |
| `aria-flow/flow-vars.sip` | Aria's own `X-Aria-Flow-Vars-Truncated: 1`, a lookup, `History-Info` without `Diversion`, and variables past 2048 bytes. |
| `aria-flow/hostile-vars.sip` | CR/LF and NUL smuggled into flow variables, a call id that is not a UUID, a lookup that is not JSON. |

## Script format

A `.sip` file is a list of steps. Each starts with a line `--- <step>`; lines before the
first step, and `#` lines at the start of a step's body, are comments.

| Step | Meaning |
| --- | --- |
| `--- account user=1099 registrar=sip:host next_hop=ip:port [transport=udp\|tcp\|tls] [expires=N] [trusted=net,net] [pbx=aria]` | add an account (password is the harness's); only a `pbx=aria` account reads `X-Aria-*` |
| `--- recv <udp\|tcp\|tls> <ip:port>` then a message | feed a message from that peer; over `tls` it arrives on the agent's own verified connection (connection 1, the certificate named for the address's IP) |
| `--- command answer\|hold\|resume call=N [sdp=HOLD]` | the harness's answer SDP (or its `sendonly` variant) |
| `--- command reject call=N code=486` | |
| `--- command hangup call=N [header=Name:value]` | |
| `--- command invite target=sip:...` | from the first account |
| `--- command refer call=N target=sip:... [replaces=M]` | |
| `--- command dtmf call=N digit=5` | INFO DTMF |
| `--- advance <ms>` | move the clock, firing each timer at its own time |
| `--- drain`, `--- remove account=N` | |

`call=N` is the Nth call to appear (by `Incoming` or `Dialing`). In a message:
- line ends are `\n` (converted to CRLF);
- `Content-Length: *` is replaced by the body's length;
- `{{KEY.Header}}` is the header from the last message the stack **sent**, where `KEY`
  is a method (`REGISTER`, `INVITE`, `BYE` ...) or a status code (`200`);
- `{{KEY.uri}}` is that request's URI, and `{{KEY.contact-user}}` is its Contact's user.

The `.out` golden lists, per step, every message sent (`@<ms> send <transport>
<addr>` then the message, one `| ` line each) and every event. Regenerate with
`BLESS=1 cargo test -p aria-sip --test traces` and review the diff: a golden is
only as good as its review.

## Digest vectors

The digest responses in the goldens were checked with Python's `hashlib`
(`MD5(MD5(user:realm:pw):nonce:nc:cnonce:auth:MD5(method:uri))`), independently of
`aria-sip-core`; `tests/register.rs` computes its expected response with the `md-5`
crate.
