# Asterisk: qualify OPTIONS from the PBX, then a call the caller abandons (CANCEL
# before the agent answers), then an INVITE to a user this agent does not have.
--- account user=1099 registrar=sip:pbx.example.com next_hop=203.0.113.5:5060
--- recv udp 203.0.113.5:5060
SIP/2.0 200 OK
Via: {{REGISTER.Via}}
Call-ID: {{REGISTER.Call-ID}}
From: {{REGISTER.From}}
To: {{REGISTER.To}};tag=ast-reg
CSeq: {{REGISTER.CSeq}}
Expires: 600
Content-Length:  0

--- recv udp 203.0.113.5:5060
OPTIONS sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKPjqualify-1
From: <sip:1099@pbx.example.com>;tag=qualify-tag
To: <sip:{{REGISTER.contact-user}}@192.0.2.10>
Contact: <sip:1099@203.0.113.5:5060>
Call-ID: qualify-7a1b2c3d
CSeq: 41730 OPTIONS
Max-Forwards: 70
User-Agent: Asterisk PBX 20.5.0
Content-Length:  0

--- recv udp 203.0.113.5:5060
INVITE sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKPjcancel-1
From: <sip:+17205550123@pbx.example.com>;tag=caller-x
To: <sip:1099@pbx.example.com>
Contact: <sip:asterisk@203.0.113.5:5060>
Call-ID: abandon-1@203.0.113.5
CSeq: 1 INVITE
Max-Forwards: 70
Content-Type: application/sdp
Content-Length: *

v=0
o=- 1 1 IN IP4 203.0.113.5
s=Asterisk
c=IN IP4 203.0.113.5
t=0 0
m=audio 18600 RTP/AVP 0
a=sendrecv
--- recv udp 203.0.113.5:5060
CANCEL sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKPjcancel-1
From: <sip:+17205550123@pbx.example.com>;tag=caller-x
To: <sip:1099@pbx.example.com>
Call-ID: abandon-1@203.0.113.5
CSeq: 1 CANCEL
Max-Forwards: 70
Content-Length:  0

--- recv udp 203.0.113.5:5060
INVITE sip:nobody@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;rport;branch=z9hG4bKPjnobody
From: <sip:+17205550123@pbx.example.com>;tag=caller-y
To: <sip:nobody@pbx.example.com>
Call-ID: nobody-1@203.0.113.5
CSeq: 1 INVITE
Content-Type: application/sdp
Content-Length: *

v=0
o=- 1 1 IN IP4 203.0.113.5
s=-
c=IN IP4 203.0.113.5
t=0 0
m=audio 18602 RTP/AVP 0
