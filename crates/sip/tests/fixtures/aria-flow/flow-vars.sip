# Aria flow headers (voice plan 3.6): variables Aria truncated itself, variables over
# 2048 bytes truncated here, a caller lookup, and History-Info without Diversion. Each
# call is refused 486 so the transcript is just the parsed InviteInfo.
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
X-Aria-Call-Id: 0b8f3a52-7c1e-4d7a-9a51-3f7f2a6c9e10
X-Aria-Flow-Vars: a=1&b=two%20words
X-Aria-Flow-Vars-Truncated: 1
X-Aria-Caller-Lookup: eyJuYW1lIjoiU2FyYWgifQ
History-Info: <sip:+13035550100@beckon.ariaroute.com>;index=1, <sip:1099@beckon.ariaroute.com;cause=480>;index=1.1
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
--- recv tcp 203.0.113.5:5060
INVITE sip:{{REGISTER.contact-user}}@192.0.2.10:5070;transport=tcp SIP/2.0
Via: SIP/2.0/TCP 203.0.113.5:5060;branch=z9hG4bK-flow-2;rport
Max-Forwards: 69
From: <sip:+13035550142@beckon.ariaroute.com>;tag=flow-2
To: <sip:1099@beckon.ariaroute.com>
Call-ID: flow-call-2@203.0.113.5
CSeq: 1 INVITE
Contact: <sip:aria@203.0.113.5:5060>
X-Aria-Call-Id: 0b8f3a52-7c1e-4d7a-9a51-3f7f2a6c9e11
X-Aria-Flow-Vars: v0=value0&v1=value1&v2=value2&v3=value3&v4=value4&v5=value5&v6=value6&v7=value7&v8=value8&v9=value9&v10=value10&v11=value11&v12=value12&v13=value13&v14=value14&v15=value15&v16=value16&v17=value17&v18=value18&v19=value19&v20=value20&v21=value21&v22=value22&v23=value23&v24=value24&v25=value25&v26=value26&v27=value27&v28=value28&v29=value29&v30=value30&v31=value31&v32=value32&v33=value33&v34=value34&v35=value35&v36=value36&v37=value37&v38=value38&v39=value39&v40=value40&v41=value41&v42=value42&v43=value43&v44=value44&v45=value45&v46=value46&v47=value47&v48=value48&v49=value49&v50=value50&v51=value51&v52=value52&v53=value53&v54=value54&v55=value55&v56=value56&v57=value57&v58=value58&v59=value59&v60=value60&v61=value61&v62=value62&v63=value63&v64=value64&v65=value65&v66=value66&v67=value67&v68=value68&v69=value69&v70=value70&v71=value71&v72=value72&v73=value73&v74=value74&v75=value75&v76=value76&v77=value77&v78=value78&v79=value79&v80=value80&v81=value81&v82=value82&v83=value83&v84=value84&v85=value85&v86=value86&v87=value87&v88=value88&v89=value89&v90=value90&v91=value91&v92=value92&v93=value93&v94=value94&v95=value95&v96=value96&v97=value97&v98=value98&v99=value99&v100=value100&v101=value101&v102=value102&v103=value103&v104=value104&v105=value105&v106=value106&v107=value107&v108=value108&v109=value109&v110=value110&v111=value111&v112=value112&v113=value113&v114=value114&v115=value115&v116=value116&v117=value117&v118=value118&v119=value119&v120=value120&v121=value121&v122=value122&v123=value123&v124=value124&v125=value125&v126=value126&v127=value127&v128=value128&v129=value129&v130=value130&v131=value131&v132=value132&v133=value133&v134=value134&v135=value135&v136=value136&v137=value137&v138=value138&v139=value139&v140=value140&v141=value141&v142=value142&v143=value143&v144=value144&v145=value145&v146=value146&v147=value147&v148=value148&v149=value149&v150=value150&v151=value151&v152=value152&v153=value153&v154=value154&v155=value155&v156=value156&v157=value157&v158=value158&v159=value159&v160=value160&v161=value161&v162=value162&v163=value163&v164=value164&v165=value165&v166=value166&v167=value167&v168=value168&v169=value169&v170=value170&v171=value171&v172=value172&v173=value173&v174=value174&v175=value175&v176=value176&v177=value177&v178=value178&v179=value179&v180=value180&v181=value181&v182=value182&v183=value183&v184=value184&v185=value185&v186=value186&v187=value187&v188=value188&v189=value189&v190=value190&v191=value191&v192=value192&v193=value193&v194=value194&v195=value195&v196=value196&v197=value197&v198=value198&v199=value199
Content-Type: application/sdp
Content-Length: *

v=0
o=aria 1 1 IN IP4 203.0.113.5
s=Aria
c=IN IP4 203.0.113.5
t=0 0
m=audio 10302 RTP/AVP 0 101
a=rtpmap:0 PCMU/8000
a=rtpmap:101 telephone-event/8000
a=sendrecv
--- command reject call=2 code=486
