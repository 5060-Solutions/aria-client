# Aria (aria-sip-proxy): REGISTER challenged the way aria-sip-stack's
# build_401_challenge does it (MD5, qop="auth", no opaque), a call from an AiStep flow
# with the X-Aria headers of voice plan 3.6, answered, and ended by the agent with
# X-Aria-Result. Hand-written; V6 replaces it with a capture.
--- account user=1099 registrar=sip:beckon.ariaroute.com next_hop=203.0.113.5:5060 transport=tcp pbx=aria
--- recv tcp 203.0.113.5:5060
SIP/2.0 401 Unauthorized
Via: {{REGISTER.Via}};received=192.0.2.10
From: {{REGISTER.From}}
To: {{REGISTER.To}}
Call-ID: {{REGISTER.Call-ID}}
CSeq: {{REGISTER.CSeq}}
WWW-Authenticate: Digest realm="beckon.ariaroute.com", nonce="b1946ac92492d2347c6235b4d2611184", algorithm=MD5, qop="auth"
Server: Aria PBX
Content-Length: 0

--- recv tcp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{REGISTER.Via}};received=192.0.2.10
From: {{REGISTER.From}}
To: {{REGISTER.To}};tag=aria-reg
Call-ID: {{REGISTER.Call-ID}}
CSeq: {{REGISTER.CSeq}}
Contact: <sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=tcp>
Expires: 300
Server: Aria PBX
Content-Length: 0

--- recv tcp 203.0.113.5:5060
INVITE sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=tcp SIP/2.0
Via: SIP/2.0/TCP 203.0.113.5:5060;branch=z9hG4bK-aria-1;rport
Max-Forwards: 69
From: "Sarah Chen" <sip:+13035550142@beckon.ariaroute.com>;tag=aria-from-1
To: <sip:1099@beckon.ariaroute.com>
Call-ID: 6f1c9d3e-2b7a-4c55-8e0f-1a2b3c4d5e6f
CSeq: 1 INVITE
Contact: <sip:aria@203.0.113.5:5060>
Allow: INVITE, ACK, CANCEL, BYE, OPTIONS, REFER, NOTIFY, INFO, UPDATE
Supported: replaces, timer
X-Aria-Call-Id: 6f1c9d3e-2b7a-4c55-8e0f-1a2b3c4d5e6f
X-Aria-Flow-Vars: menu=reservations&lang=en&dnis=%2B13035550100
X-Aria-Caller-Lookup: eyJuYW1lIjoiU2FyYWggQ2hlbiIsInZpcCI6dHJ1ZX0
Diversion: <sip:+13035550100@beckon.ariaroute.com>;reason=no-answer;counter=1
Content-Type: application/sdp
Content-Length: *

v=0
o=aria 4021 4021 IN IP4 203.0.113.5
s=Aria
c=IN IP4 203.0.113.5
t=0 0
m=audio 10240 RTP/AVP 0 8 101
a=rtpmap:0 PCMU/8000
a=rtpmap:8 PCMA/8000
a=rtpmap:101 telephone-event/8000
a=fmtp:101 0-16
a=ptime:20
a=sendrecv
--- command answer call=1
--- recv tcp 203.0.113.5:5060
ACK sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=tcp SIP/2.0
Via: SIP/2.0/TCP 203.0.113.5:5060;branch=z9hG4bK-aria-2;rport
Max-Forwards: 70
From: "Sarah Chen" <sip:+13035550142@beckon.ariaroute.com>;tag=aria-from-1
To: {{200.To}}
Call-ID: 6f1c9d3e-2b7a-4c55-8e0f-1a2b3c4d5e6f
CSeq: 1 ACK
Content-Length: 0

--- advance 5000
--- command hangup call=1 header=X-Aria-Result:transfer;label=events
--- recv tcp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{BYE.Via}}
From: {{BYE.From}}
To: {{BYE.To}}
Call-ID: {{BYE.Call-ID}}
CSeq: {{BYE.CSeq}}
Server: Aria PBX
Content-Length: 0

