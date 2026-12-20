# Asterisk 20.6.0 (Ubuntu 24.04 package, chan_pjsip, transport-tls, media_encryption=sdes,
# rewrite_contact=yes), CAPTURED by the V7 interop run (scripts/voice-interop-asterisk.sh,
# res_pjsip_logger). Asterisk's messages are verbatim; only what names this run's dialog
# is templated (the agent's tags, Call-ID, CSeq and Contact user) and the TLS source
# (172.18.0.1:57402, Docker's bridge gateway) is kept as Asterisk wrote it. The REFER
# answer and NOTIFYs come from the same run's voicemail transfer, moved onto this dialog.
# Dialect, compared with ../asterisk/ (hand-written): algorithm=MD5 in upper case, the
# 401's To tag is the request's branch, ";alias" on Via, the rewritten Request-URI with
# transport=TLS, "histinfo" in Supported, maxptime 140, a single AES_CM_128_HMAC_SHA1_80
# crypto line, and NOTIFY sipfrag 100 then 200 (no 180).
--- account user=1099 registrar=sips:127.0.0.1:15061 next_hop=127.0.0.1:15061 transport=tls expires=600
--- recv tls 127.0.0.1:15061
SIP/2.0 401 Unauthorized
Via: {{REGISTER.Via}};received=172.18.0.1
Call-ID: {{REGISTER.Call-ID}}
From: {{REGISTER.From}}
To: {{REGISTER.To}};tag=z9hG4bK243f1ebff7d9223ff28ab82e
CSeq: {{REGISTER.CSeq}}
WWW-Authenticate: Digest realm="asterisk",nonce="1793307937/3bae21460e50461dc9a169dd98244894",opaque="434b8e0b7606a89c",algorithm=MD5,qop="auth"
Server: Asterisk PBX (regular-voice interop)
Content-Length:  0

--- recv tls 127.0.0.1:15061
SIP/2.0 200 OK
Via: {{REGISTER.Via}};received=172.18.0.1
Call-ID: {{REGISTER.Call-ID}}
From: {{REGISTER.From}}
To: {{REGISTER.To}};tag=z9hG4bKf6099a109fc1fa5070acbba3
CSeq: {{REGISTER.CSeq}}
Date: Thu, 29 Oct 2026 21:05:37 GMT
Contact: <sips:{{REGISTER.contact-user}}@127.0.0.1:5060;transport=TLS;ob>;expires=599
Expires: 600
Server: Asterisk PBX (regular-voice interop)
Content-Length:  0

--- recv tls 127.0.0.1:15061
INVITE sips:{{REGISTER.contact-user}}@172.18.0.1:57402;transport=TLS;ob SIP/2.0
Via: SIP/2.0/TLS 127.0.0.1:15061;rport;branch=z9hG4bKPjd90f7121-1ef1-412d-9b5d-11b578839e8e;alias
From: <sip:2001@172.18.0.2>;tag=fc5417cb-5dd5-4417-96c2-310ff882ac77
To: <sips:{{REGISTER.contact-user}}@172.18.0.1;ob>
Contact: <sips:asterisk@127.0.0.1:15061;transport=TLS>
Call-ID: b715fe7c-cbb8-4f37-9f1f-462a6cc2ba97
CSeq: 22230 INVITE
Allow: OPTIONS, REGISTER, SUBSCRIBE, NOTIFY, PUBLISH, INVITE, ACK, BYE, CANCEL, UPDATE, PRACK, MESSAGE, INFO, REFER
Supported: 100rel, timer, replaces, norefersub, histinfo
Session-Expires: 1800
Min-SE: 90
Max-Forwards: 70
User-Agent: Asterisk PBX (regular-voice interop)
Content-Type: application/sdp
Content-Length: *

v=0
o=- 1288917170 1288917170 IN IP4 127.0.0.1
s=Asterisk
c=IN IP4 127.0.0.1
t=0 0
m=audio 21008 RTP/SAVP 0 101
a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:4Zhoa0OOo+YbTIr3OsuGI1iwzC43C6h+MHlNxjKy
a=rtpmap:0 PCMU/8000
a=rtpmap:101 telephone-event/8000
a=fmtp:101 0-16
a=ptime:20
a=maxptime:140
a=sendrecv
--- command answer call=1
--- recv tls 127.0.0.1:15061
ACK sips:{{REGISTER.contact-user}}@172.18.0.1:57402;transport=TLS;ob SIP/2.0
Via: SIP/2.0/TLS 127.0.0.1:15061;rport;branch=z9hG4bKPj513d6b49-b208-42d5-a71b-1c5267b9b927;alias
From: <sip:2001@172.18.0.2>;tag=fc5417cb-5dd5-4417-96c2-310ff882ac77
To: {{200.To}}
Call-ID: b715fe7c-cbb8-4f37-9f1f-462a6cc2ba97
CSeq: 22230 ACK
Max-Forwards: 70
User-Agent: Asterisk PBX (regular-voice interop)
Content-Length:  0

--- command refer call=1 target=sip:2003@127.0.0.1
--- recv tls 127.0.0.1:15061
SIP/2.0 202 Accepted
Via: {{REFER.Via}};received=172.18.0.1
Call-ID: {{REFER.Call-ID}}
From: {{REFER.From}}
To: {{REFER.To}}
CSeq: {{REFER.CSeq}}
Expires: 600
Contact: <sip:asterisk@127.0.0.1:15061;transport=TLS>
Allow: OPTIONS, REGISTER, SUBSCRIBE, NOTIFY, PUBLISH, INVITE, ACK, BYE, CANCEL, UPDATE, PRACK, MESSAGE, INFO, REFER
Supported: 100rel, timer, replaces, norefersub
Server: Asterisk PBX (regular-voice interop)
Content-Length:  0

--- recv tls 127.0.0.1:15061
NOTIFY sips:{{REGISTER.contact-user}}@172.18.0.1:57402;transport=TLS;ob SIP/2.0
Via: SIP/2.0/TLS 127.0.0.1:15061;rport;branch=z9hG4bKPj201c097b-2873-4621-9334-e8c64acc6774;alias
From: <sip:2001@172.18.0.2>;tag=fc5417cb-5dd5-4417-96c2-310ff882ac77
To: {{200.To}}
Contact: <sips:asterisk@127.0.0.1:15061;transport=TLS>
Call-ID: b715fe7c-cbb8-4f37-9f1f-462a6cc2ba97
CSeq: 22231 NOTIFY
Event: refer
Subscription-State: active;expires=599
Allow-Events: presence, dialog, message-summary, refer
Max-Forwards: 70
User-Agent: Asterisk PBX (regular-voice interop)
Content-Type: message/sipfrag;version=2.0
Content-Length: *

SIP/2.0 100 Trying
--- recv tls 127.0.0.1:15061
NOTIFY sips:{{REGISTER.contact-user}}@172.18.0.1:57402;transport=TLS;ob SIP/2.0
Via: SIP/2.0/TLS 127.0.0.1:15061;rport;branch=z9hG4bKPj6dd7212b-93ad-4923-a677-a7d8fac5090b;alias
From: <sip:2001@172.18.0.2>;tag=fc5417cb-5dd5-4417-96c2-310ff882ac77
To: {{200.To}}
Contact: <sips:asterisk@127.0.0.1:15061;transport=TLS>
Call-ID: b715fe7c-cbb8-4f37-9f1f-462a6cc2ba97
CSeq: 22232 NOTIFY
Event: refer
Subscription-State: terminated;reason=noresource
Allow-Events: presence, dialog, message-summary, refer
Max-Forwards: 70
User-Agent: Asterisk PBX (regular-voice interop)
Content-Type: message/sipfrag;version=2.0
Content-Length: *

SIP/2.0 200 OK
--- recv tls 127.0.0.1:15061
SIP/2.0 200 OK
Via: {{BYE.Via}};received=172.18.0.1
Call-ID: {{BYE.Call-ID}}
From: {{BYE.From}}
To: {{BYE.To}}
CSeq: {{BYE.CSeq}}
Server: Asterisk PBX (regular-voice interop)
Content-Length:  0
