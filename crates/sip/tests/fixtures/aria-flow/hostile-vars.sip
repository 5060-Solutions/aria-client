# Hostile flow headers: CR/LF and NUL smuggled into variable values and keys, a call
# id that is not a UUID, and a caller lookup that is not JSON. The bad parts are
# dropped; the call itself still arrives.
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
Via: SIP/2.0/TCP 203.0.113.5:5060;branch=z9hG4bK-flow-1;rport
Max-Forwards: 69
From: <sip:+13035550142@beckon.ariaroute.com>;tag=flow-1
To: <sip:1099@beckon.ariaroute.com>
Call-ID: flow-call-1@203.0.113.5
CSeq: 1 INVITE
Contact: <sip:aria@203.0.113.5:5060>
X-Aria-Call-Id: ../../etc/passwd
X-Aria-Flow-Vars: ok=yes&inj=a%0D%0AX-Injected%3A%201&nul=%00&bad%0Akey=1&also_ok=fine
X-Aria-Caller-Lookup: bm90IGpzb24
Content-Type: application/sdp
Content-Length: *

v=0
o=aria 1 1 IN IP4 203.0.113.5
s=Aria
c=IN IP4 203.0.113.5
t=0 0
m=audio 10301 RTP/AVP 0 101
a=rtpmap:0 PCMU/8000
a=rtpmap:101 telephone-event/8000
a=sendrecv
--- command reject call=1 code=486
