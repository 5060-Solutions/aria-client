# Aria: a call, then a blind transfer by REFER. Aria answers 202 and reports the
# target's progress in NOTIFY message/sipfrag (aria-call-ctrl's transfer), and the
# agent leaves with a BYE once the target answers. Hand-written.
--- account user=1099 registrar=sip:beckon.ariaroute.com next_hop=203.0.113.5:5060 transport=tcp pbx=aria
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
Via: SIP/2.0/TCP 203.0.113.5:5060;branch=z9hG4bK-aria-b1;rport
Max-Forwards: 69
From: <sip:+13035550142@beckon.ariaroute.com>;tag=aria-b
To: <sip:1099@beckon.ariaroute.com>
Call-ID: 0b8f3a52-7c1e-4d7a-9a51-3f7f2a6c9e10
CSeq: 1 INVITE
Contact: <sip:aria@203.0.113.5:5060>
Allow: INVITE, ACK, CANCEL, BYE, OPTIONS, REFER, NOTIFY, INFO
Content-Type: application/sdp
Content-Length: *

v=0
o=aria 1 1 IN IP4 203.0.113.5
s=Aria
c=IN IP4 203.0.113.5
t=0 0
m=audio 10242 RTP/AVP 0 101
a=rtpmap:0 PCMU/8000
a=rtpmap:101 telephone-event/8000
a=sendrecv
--- command answer call=1
--- recv tcp 203.0.113.5:5060
ACK sip:{{REGISTER.contact-user}}@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/TCP 203.0.113.5:5060;branch=z9hG4bK-aria-b2;rport
From: <sip:+13035550142@beckon.ariaroute.com>;tag=aria-b
To: {{200.To}}
Call-ID: 0b8f3a52-7c1e-4d7a-9a51-3f7f2a6c9e10
CSeq: 1 ACK
Content-Length: 0

--- command refer call=1 target=sip:205@beckon.ariaroute.com
--- recv tcp 203.0.113.5:5060
SIP/2.0 202 Accepted
Via: {{REFER.Via}}
From: {{REFER.From}}
To: {{REFER.To}}
Call-ID: {{REFER.Call-ID}}
CSeq: {{REFER.CSeq}}
Content-Length: 0

--- recv tcp 203.0.113.5:5060
NOTIFY sip:{{REGISTER.contact-user}}@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/TCP 203.0.113.5:5060;branch=z9hG4bK-aria-b3;rport
From: <sip:+13035550142@beckon.ariaroute.com>;tag=aria-b
To: {{200.To}}
Call-ID: 0b8f3a52-7c1e-4d7a-9a51-3f7f2a6c9e10
CSeq: 2 NOTIFY
Event: refer
Subscription-State: active;expires=60
Content-Type: message/sipfrag;version=2.0
Content-Length: *

SIP/2.0 180 Ringing
--- recv tcp 203.0.113.5:5060
NOTIFY sip:{{REGISTER.contact-user}}@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/TCP 203.0.113.5:5060;branch=z9hG4bK-aria-b4;rport
From: <sip:+13035550142@beckon.ariaroute.com>;tag=aria-b
To: {{200.To}}
Call-ID: 0b8f3a52-7c1e-4d7a-9a51-3f7f2a6c9e10
CSeq: 3 NOTIFY
Event: refer
Subscription-State: terminated;reason=noresource
Content-Type: message/sipfrag;version=2.0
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

