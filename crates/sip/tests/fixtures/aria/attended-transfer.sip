# Aria (aria-cloud-pbx #292): attended transfer from the agent. The REGISTER is
# challenged in the tenant's realm; the agent holds the caller, places its consult
# call to 205 inside the tenant (challenged with 407 in that realm and answered with
# the account's credentials), then REFERs the caller's dialog with Replaces naming
# the consult dialog by both tags. Aria answers 202, NOTIFY 200, and the agent
# leaves. Aria's NOTIFY here has one Content-Length (see voice-pbx.md: the shipped
# builder adds a second). Hand-written in Aria's header style.
--- account user=1099 registrar=sip:beckon.ariaroute.com next_hop=203.0.113.5:5060 transport=tcp pbx=aria
--- recv tcp 203.0.113.5:5060
SIP/2.0 401 Unauthorized
Via: {{REGISTER.Via}}
From: {{REGISTER.From}}
To: {{REGISTER.To}};tag=aria-reg
Call-ID: {{REGISTER.Call-ID}}
CSeq: {{REGISTER.CSeq}}
WWW-Authenticate: Digest realm="beckon.ariaroute.com", nonce="5f1d0c2a9b8e7d6c5f4e3d2c1b0a9f8e", algorithm=MD5, qop="auth"
Content-Length: 0

--- recv tcp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{REGISTER.Via}}
From: {{REGISTER.From}}
To: {{REGISTER.To}};tag=aria-reg
Call-ID: {{REGISTER.Call-ID}}
CSeq: {{REGISTER.CSeq}}
Expires: 300
Content-Length: 0

--- recv tcp 203.0.113.5:5060
INVITE sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=tcp SIP/2.0
Via: SIP/2.0/TCP 203.0.113.5:5060;branch=z9hG4bK-aria-a1;rport
Max-Forwards: 69
From: <sip:+13035550142@beckon.ariaroute.com>;tag=aria-a
To: <sip:1099@beckon.ariaroute.com>
Call-ID: 6d2b9e41-0c7a-4f3e-8b1d-2a9c7e5f3b80
CSeq: 1 INVITE
Contact: <sip:pbx@203.0.113.5:5060;transport=tcp>
Allow: INVITE, ACK, CANCEL, BYE, OPTIONS, REFER, NOTIFY, INFO
X-Aria-Call-Id: 2f8c5a10-4b7e-4d21-9c3a-6e1f0b7d8a92
Content-Type: application/sdp
Content-Length: *

v=0
o=aria 1706274345 1 IN IP4 203.0.113.5
s=Aria PBX
c=IN IP4 203.0.113.5
t=0 0
m=audio 10242 RTP/AVP 0 101
a=rtpmap:0 PCMU/8000
a=rtpmap:101 telephone-event/8000
a=sendrecv
--- command answer call=1
--- recv tcp 203.0.113.5:5060
ACK sip:{{REGISTER.contact-user}}@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/TCP 203.0.113.5:5060;branch=z9hG4bK-aria-a2;rport
From: <sip:+13035550142@beckon.ariaroute.com>;tag=aria-a
To: {{200.To}}
Call-ID: 6d2b9e41-0c7a-4f3e-8b1d-2a9c7e5f3b80
CSeq: 1 ACK
Content-Length: 0

--- command hold call=1 sdp=HOLD
--- recv tcp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{INVITE.Via}}
From: {{INVITE.From}}
To: {{INVITE.To}}
Call-ID: {{INVITE.Call-ID}}
CSeq: {{INVITE.CSeq}}
Contact: <sip:pbx@203.0.113.5:5060;transport=tcp>
Content-Type: application/sdp
Content-Length: *

v=0
o=aria 1706274345 2 IN IP4 203.0.113.5
s=Aria PBX
c=IN IP4 203.0.113.5
t=0 0
m=audio 10242 RTP/AVP 0 101
a=rtpmap:0 PCMU/8000
a=rtpmap:101 telephone-event/8000
a=recvonly
--- command invite target=sip:205@beckon.ariaroute.com
--- recv tcp 203.0.113.5:5060
SIP/2.0 407 Proxy Authentication Required
Via: {{INVITE.Via}}
From: {{INVITE.From}}
To: {{INVITE.To}};tag=aria-407
Call-ID: {{INVITE.Call-ID}}
CSeq: {{INVITE.CSeq}}
Proxy-Authenticate: Digest realm="beckon.ariaroute.com", nonce="0a1b2c3d4e5f60718293a4b5c6d7e8f9", algorithm=MD5, qop="auth"
Content-Length: 0

--- recv tcp 203.0.113.5:5060
SIP/2.0 180 Ringing
Via: {{INVITE.Via}}
From: {{INVITE.From}}
To: {{INVITE.To}};tag=aria-c
Call-ID: {{INVITE.Call-ID}}
CSeq: {{INVITE.CSeq}}
Contact: <sip:pbx@203.0.113.5:5060;transport=tcp>
Content-Length: 0

--- recv tcp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{INVITE.Via}}
From: {{INVITE.From}}
To: {{INVITE.To}};tag=aria-c
Call-ID: {{INVITE.Call-ID}}
CSeq: {{INVITE.CSeq}}
Contact: <sip:pbx@203.0.113.5:5060;transport=tcp>
Content-Type: application/sdp
Content-Length: *

v=0
o=aria 1706274399 1 IN IP4 203.0.113.5
s=Aria PBX
c=IN IP4 203.0.113.5
t=0 0
m=audio 10246 RTP/AVP 0 101
a=rtpmap:0 PCMU/8000
a=rtpmap:101 telephone-event/8000
a=sendrecv
--- command refer call=1 target=sip:205@beckon.ariaroute.com replaces=2
--- recv tcp 203.0.113.5:5060
SIP/2.0 202 Accepted
Via: {{REFER.Via}}
From: {{REFER.From}}
To: {{REFER.To}}
Call-ID: {{REFER.Call-ID}}
CSeq: {{REFER.CSeq}}
Content-Length: 0

--- recv tcp 203.0.113.5:5060
NOTIFY sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=tcp SIP/2.0
Via: SIP/2.0/TCP 203.0.113.5:5060;branch=z9hG4bK-aria-a3;rport
From: <sip:+13035550142@beckon.ariaroute.com>;tag=aria-a
To: {{200.To}}
Call-ID: 6d2b9e41-0c7a-4f3e-8b1d-2a9c7e5f3b80
CSeq: 2 NOTIFY
Event: refer
Subscription-State: terminated;reason=noresource
Content-Type: message/sipfrag
Content-Length: *

SIP/2.0 200 OK
--- recv tcp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{BYE.Via}}
From: {{BYE.From}}
To: {{BYE.To}}
Call-ID: {{BYE.Call-ID}}
CSeq: {{BYE.CSeq}}
Content-Length: 0

