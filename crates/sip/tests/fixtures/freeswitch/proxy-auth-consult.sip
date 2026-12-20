# FreeSWITCH: an outgoing consult call challenged with 407 (sofia's auth-calls on the
# internal profile), retried with Proxy-Authorization, answered, and hung up.
--- account user=1099 registrar=sip:10.0.0.2 next_hop=203.0.113.5:5060
--- recv udp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{REGISTER.Via}}
From: {{REGISTER.From}}
To: {{REGISTER.To}};tag=Fsreg
Call-ID: {{REGISTER.Call-ID}}
CSeq: {{REGISTER.CSeq}}
Contact: <sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp>;expires=600
Content-Length: 0

--- command invite target=sip:1001@10.0.0.2
--- recv udp 203.0.113.5:5060
SIP/2.0 407 Proxy Authentication Required
Via: {{INVITE.Via}}
From: {{INVITE.From}}
To: {{INVITE.To}};tag=Fs407
Call-ID: {{INVITE.Call-ID}}
CSeq: {{INVITE.CSeq}}
User-Agent: FreeSWITCH-mod_sofia/1.10.12-release~64bit
Proxy-Authenticate: Digest realm="10.0.0.2", nonce="7f1e2d3c-4d3f-11ef-9a8b-0242ac120002", algorithm=MD5, qop="auth"
Content-Length: 0

--- recv udp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{INVITE.Via}}
From: {{INVITE.From}}
To: {{INVITE.To}};tag=Fs1001
Call-ID: {{INVITE.Call-ID}}
CSeq: {{INVITE.CSeq}}
Contact: <sip:1001@203.0.113.5:5060;transport=udp>
Record-Route: <sip:203.0.113.5;lr>
Allow: INVITE, ACK, BYE, CANCEL, OPTIONS, INFO, UPDATE, REFER, NOTIFY
Session-Expires: 1800;refresher=uas
Content-Type: application/sdp
Content-Length: *

v=0
o=FreeSWITCH 1 2 IN IP4 203.0.113.5
s=FreeSWITCH
c=IN IP4 203.0.113.5
t=0 0
m=audio 16390 RTP/AVP 0 101
a=rtpmap:0 PCMU/8000
a=rtpmap:101 telephone-event/8000
--- command dtmf call=1 digit=7
--- command hangup call=1
--- recv udp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{BYE.Via}}
From: {{BYE.From}}
To: {{BYE.To}}
Call-ID: {{BYE.Call-ID}}
CSeq: {{BYE.CSeq}}
Content-Length: 0

