# FreeSWITCH 1.10 (mod_sofia): REGISTER challenged with the IP as realm, a call with
# session timers (FreeSWITCH refreshes as UAC), INFO DTMF, a hold re-INVITE from
# FreeSWITCH answered by the agent, and then FreeSWITCH stops refreshing, so the
# agent ends the call when the session expires. Hand-written in sofia's style.
--- account user=1099 registrar=sip:10.0.0.2 next_hop=203.0.113.5:5060
--- recv udp 203.0.113.5:5060
SIP/2.0 401 Unauthorized
Via: {{REGISTER.Via}};received=192.0.2.10
From: {{REGISTER.From}}
To: {{REGISTER.To}};tag=Fs8e3QaB1gN0K
Call-ID: {{REGISTER.Call-ID}}
CSeq: {{REGISTER.CSeq}}
User-Agent: FreeSWITCH-mod_sofia/1.10.12-release~64bit
Allow: INVITE, ACK, BYE, CANCEL, OPTIONS, MESSAGE, INFO, UPDATE, REGISTER, REFER, NOTIFY
Supported: timer, path, replaces
WWW-Authenticate: Digest realm="10.0.0.2", nonce="2b6e1a5c-4d3f-11ef-9a8b-0242ac120002", algorithm=MD5, qop="auth"
Content-Length: 0

--- recv udp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{REGISTER.Via}};received=192.0.2.10
From: {{REGISTER.From}}
To: {{REGISTER.To}};tag=Fs8e3QaB1gN0K
Call-ID: {{REGISTER.Call-ID}}
CSeq: {{REGISTER.CSeq}}
Contact: <sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp>;expires=600
Date: Tue, 29 Oct 2026 18:00:00 GMT
User-Agent: FreeSWITCH-mod_sofia/1.10.12-release~64bit
Content-Length: 0

--- recv udp 203.0.113.5:5060
INVITE sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKS7m4cU9a2X
Max-Forwards: 69
From: "Ana" <sip:+14155550111@10.0.0.2>;tag=3Qe1tH8cNpr4K
To: <sip:1099@10.0.0.2>
Call-ID: 8a7b6c5d-4e3f-2a1b-0c9d-8e7f6a5b4c3d
CSeq: 105811283 INVITE
Contact: <sip:mod_sofia@203.0.113.5:5060>
User-Agent: FreeSWITCH-mod_sofia/1.10.12-release~64bit
Allow: INVITE, ACK, BYE, CANCEL, OPTIONS, MESSAGE, INFO, UPDATE, REGISTER, REFER, NOTIFY
Supported: timer, path, replaces
Allow-Events: talk, hold, conference, refer
Session-Expires: 120;refresher=uac
Min-SE: 120
Remote-Party-ID: "Ana" <sip:+14155550111@10.0.0.2>;party=calling;screen=yes;privacy=off
Content-Type: application/sdp
Content-Disposition: session
Content-Length: *

v=0
o=FreeSWITCH 1729890000 1729890001 IN IP4 203.0.113.5
s=FreeSWITCH
c=IN IP4 203.0.113.5
t=0 0
m=audio 16384 RTP/AVP 102 0 8 101
a=rtpmap:102 opus/48000/2
a=fmtp:102 useinbandfec=1; maxplaybackrate=16000
a=rtpmap:0 PCMU/8000
a=rtpmap:8 PCMA/8000
a=rtpmap:101 telephone-event/8000
a=fmtp:101 0-16
a=ptime:20
a=rtcp:16385 IN IP4 203.0.113.5
--- command answer call=1
--- recv udp 203.0.113.5:5060
ACK sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKack1
Max-Forwards: 70
From: "Ana" <sip:+14155550111@10.0.0.2>;tag=3Qe1tH8cNpr4K
To: {{200.To}}
Call-ID: 8a7b6c5d-4e3f-2a1b-0c9d-8e7f6a5b4c3d
CSeq: 105811283 ACK
Content-Length: 0

--- recv udp 203.0.113.5:5060
INFO sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKinfo1
Max-Forwards: 70
From: "Ana" <sip:+14155550111@10.0.0.2>;tag=3Qe1tH8cNpr4K
To: {{200.To}}
Call-ID: 8a7b6c5d-4e3f-2a1b-0c9d-8e7f6a5b4c3d
CSeq: 105811284 INFO
Content-Type: application/dtmf-relay
Content-Length: *

Signal=0
Duration=250
--- recv udp 203.0.113.5:5060
INVITE sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKhold1
Max-Forwards: 70
From: "Ana" <sip:+14155550111@10.0.0.2>;tag=3Qe1tH8cNpr4K
To: {{200.To}}
Call-ID: 8a7b6c5d-4e3f-2a1b-0c9d-8e7f6a5b4c3d
CSeq: 105811285 INVITE
Contact: <sip:mod_sofia@203.0.113.5:5060>
Session-Expires: 120;refresher=uac
Content-Type: application/sdp
Content-Length: *

v=0
o=FreeSWITCH 1729890000 1729890002 IN IP4 203.0.113.5
s=FreeSWITCH
c=IN IP4 203.0.113.5
t=0 0
m=audio 16384 RTP/AVP 102 101
a=rtpmap:102 opus/48000/2
a=rtpmap:101 telephone-event/8000
a=sendonly
--- command answer call=1 sdp=HOLD
--- recv udp 203.0.113.5:5060
ACK sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKack2
Max-Forwards: 70
From: "Ana" <sip:+14155550111@10.0.0.2>;tag=3Qe1tH8cNpr4K
To: {{200.To}}
Call-ID: 8a7b6c5d-4e3f-2a1b-0c9d-8e7f6a5b4c3d
CSeq: 105811285 ACK
Content-Length: 0

--- advance 89000
--- recv udp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{BYE.Via}}
From: {{BYE.From}}
To: {{BYE.To}}
Call-ID: {{BYE.Call-ID}}
CSeq: {{BYE.CSeq}}
Content-Length: 0

