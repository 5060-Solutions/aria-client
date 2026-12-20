# Asterisk 20 (chan_pjsip): REGISTER challenged with opaque and lowercase md5, a call,
# a consult call from the agent to 201, then attended transfer: REFER with
# Replaces=<consult dialog>. Hand-written in PJSIP's header style.
--- account user=1099 registrar=sip:pbx.example.com next_hop=203.0.113.5:5060 expires=3600
--- recv udp 203.0.113.5:5060
SIP/2.0 401 Unauthorized
Via: {{REGISTER.Via}};received=192.0.2.10
Call-ID: {{REGISTER.Call-ID}}
From: {{REGISTER.From}}
To: {{REGISTER.To}};tag=z9hG4bKPjast-reg
CSeq: {{REGISTER.CSeq}}
WWW-Authenticate: Digest realm="asterisk",nonce="1729900000/8f2c0a1e6b3d4e5f",opaque="5d6c3f1e2a4b7c8d",algorithm=md5,qop="auth"
Server: Asterisk PBX 20.5.0
Content-Length:  0

--- recv udp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{REGISTER.Via}};received=192.0.2.10
Call-ID: {{REGISTER.Call-ID}}
From: {{REGISTER.From}}
To: {{REGISTER.To}};tag=z9hG4bKPjast-reg
CSeq: {{REGISTER.CSeq}}
Date: Tue, 29 Oct 2026 18:00:00 GMT
Contact: <sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp>;expires=3599
Expires: 3600
Server: Asterisk PBX 20.5.0
Content-Length:  0

--- recv udp 203.0.113.5:5060
INVITE sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKPj6a1d0c55-2f43-4f0b-9d4e-1c7e2b3a4d5f
From: "Marco" <sip:+17205550199@pbx.example.com>;tag=4b9e2c7a-1f0d-4e3b-8a6c-5d2f1e0b9c8a
To: <sip:1099@pbx.example.com>
Contact: <sip:asterisk@203.0.113.5:5060>
Call-ID: 3c0b2a19-8e7f-4d6c-b5a4-938271605f4e
CSeq: 9204 INVITE
Allow: OPTIONS, REGISTER, SUBSCRIBE, NOTIFY, PUBLISH, INVITE, ACK, BYE, CANCEL, UPDATE, PRACK, MESSAGE, REFER
Supported: 100rel, timer, replaces, norefersub
Session-Expires: 1800
Min-SE: 90
P-Asserted-Identity: "Marco" <sip:+17205550199@pbx.example.com>
Max-Forwards: 70
User-Agent: Asterisk PBX 20.5.0
Content-Type: application/sdp
Content-Length: *

v=0
o=- 1856924352 1856924352 IN IP4 203.0.113.5
s=Asterisk
c=IN IP4 203.0.113.5
t=0 0
m=audio 18520 RTP/AVP 0 8 101
a=rtpmap:0 PCMU/8000
a=rtpmap:8 PCMA/8000
a=rtpmap:101 telephone-event/8000
a=fmtp:101 0-16
a=ptime:20
a=maxptime:150
a=sendrecv
--- command answer call=1
--- recv udp 203.0.113.5:5060
ACK sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKPjack-9204
From: "Marco" <sip:+17205550199@pbx.example.com>;tag=4b9e2c7a-1f0d-4e3b-8a6c-5d2f1e0b9c8a
To: {{200.To}}
Call-ID: 3c0b2a19-8e7f-4d6c-b5a4-938271605f4e
CSeq: 9204 ACK
Max-Forwards: 70
Content-Length:  0

--- command hold call=1 sdp=HOLD
--- recv udp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{INVITE.Via}}
Call-ID: {{INVITE.Call-ID}}
From: {{INVITE.From}}
To: {{INVITE.To}}
CSeq: {{INVITE.CSeq}}
Contact: <sip:asterisk@203.0.113.5:5060>
Content-Type: application/sdp
Content-Length: *

v=0
o=- 1856924352 1856924353 IN IP4 203.0.113.5
s=Asterisk
c=IN IP4 203.0.113.5
t=0 0
m=audio 18520 RTP/AVP 0 101
a=rtpmap:0 PCMU/8000
a=rtpmap:101 telephone-event/8000
a=recvonly
--- command invite target=sip:201@pbx.example.com
--- recv udp 203.0.113.5:5060
SIP/2.0 100 Trying
Via: {{INVITE.Via}}
Call-ID: {{INVITE.Call-ID}}
From: {{INVITE.From}}
To: {{INVITE.To}}
CSeq: {{INVITE.CSeq}}
Content-Length:  0

--- recv udp 203.0.113.5:5060
SIP/2.0 180 Ringing
Via: {{INVITE.Via}}
Call-ID: {{INVITE.Call-ID}}
From: {{INVITE.From}}
To: {{INVITE.To}};tag=ast-201
CSeq: {{INVITE.CSeq}}
Contact: <sip:201@203.0.113.5:5060>
Content-Length:  0

--- recv udp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{INVITE.Via}}
Call-ID: {{INVITE.Call-ID}}
From: {{INVITE.From}}
To: {{INVITE.To}};tag=ast-201
CSeq: {{INVITE.CSeq}}
Contact: <sip:201@203.0.113.5:5060>
Allow: OPTIONS, INVITE, ACK, BYE, CANCEL, UPDATE, REFER
Content-Type: application/sdp
Content-Length: *

v=0
o=- 99 99 IN IP4 203.0.113.5
s=Asterisk
c=IN IP4 203.0.113.5
t=0 0
m=audio 18522 RTP/AVP 0 101
a=rtpmap:0 PCMU/8000
a=rtpmap:101 telephone-event/8000
a=sendrecv
--- command refer call=1 target=sip:201@pbx.example.com replaces=2
--- recv udp 203.0.113.5:5060
SIP/2.0 202 Accepted
Via: {{REFER.Via}}
Call-ID: {{REFER.Call-ID}}
From: {{REFER.From}}
To: {{REFER.To}}
CSeq: {{REFER.CSeq}}
Content-Length:  0

--- recv udp 203.0.113.5:5060
NOTIFY sip:{{REGISTER.contact-user}}@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKPjnotify-1
From: "Marco" <sip:+17205550199@pbx.example.com>;tag=4b9e2c7a-1f0d-4e3b-8a6c-5d2f1e0b9c8a
To: {{200.To}}
Call-ID: 3c0b2a19-8e7f-4d6c-b5a4-938271605f4e
CSeq: 9205 NOTIFY
Event: refer
Subscription-State: terminated;reason=noresource
Content-Type: message/sipfrag;version=2.0
Content-Length: *

SIP/2.0 200 OK
--- recv udp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{BYE.Via}}
Call-ID: {{BYE.Call-ID}}
From: {{BYE.From}}
To: {{BYE.To}}
CSeq: {{BYE.CSeq}}
Content-Length:  0

--- recv udp 203.0.113.5:5060
BYE sip:{{REGISTER.contact-user}}@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKPjbye-201
From: {{INVITE.To}};tag=ast-201
To: {{INVITE.From}}
Call-ID: {{INVITE.Call-ID}}
CSeq: 102 BYE
Content-Length:  0

