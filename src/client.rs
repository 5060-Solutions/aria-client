//! Exportable Aria voice client runtime built on `aria-sip` and `aria-media`.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use aria_media::{
    JitterTargets, LocalMedia, MediaConfig, Negotiated, PendingOffer, PortLease, PortPool,
    SrtpPolicy, accept_answer, answer_sdp, offer_sdp,
};
use aria_sip::runtime::{SipHandle, SipRuntime, TlsConfig, TrustRoots, os_seed};
use aria_sip::{
    AccountConfig, AccountId as SipAccountId, CallId as SipCallId, Command as SipCommand, IpNet,
    Listener, RegFailure, Secret, SipEvent, SipStack, StackConfig, Uri,
};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::audio::{ActiveMedia, CallAudio};
use crate::external::ExternalCall;
use crate::sdp::{answer_direction_for, sdp_direction, sdp_with_direction};
use crate::types::{
    AccountSpec, CallDirection, CallInfo, CallProgress, CallState, ClientConfig, ClientError,
    ClientEvent, EndReason, FlowInfo, RegistrationState, SipTransport,
};

/// Client-level command dispatched to the background actor.
enum ActorCmd {
    Register(Box<AccountSpec>, oneshot::Sender<Result<u64, ClientError>>),
    Unregister(u64, oneshot::Sender<Result<(), ClientError>>),
    Dial {
        account_id: u64,
        target: String,
        reply: oneshot::Sender<Result<u64, ClientError>>,
    },
    Answer(u64, oneshot::Sender<Result<(), ClientError>>),
    Decline(u64, u16, oneshot::Sender<Result<(), ClientError>>),
    Hangup(u64, oneshot::Sender<Result<(), ClientError>>),
    SetHold(u64, bool, oneshot::Sender<Result<(), ClientError>>),
    SetMute(u64, bool, oneshot::Sender<Result<(), ClientError>>),
    SendDtmf(u64, char, oneshot::Sender<Result<(), ClientError>>),
    TransferBlind(u64, String, oneshot::Sender<Result<(), ClientError>>),
    TransferAttended(u64, u64, oneshot::Sender<Result<(), ClientError>>),
    TakeAudio(u64, oneshot::Sender<Option<CallAudio>>),
    Snapshot(oneshot::Sender<Vec<CallInfo>>),
    Shutdown(oneshot::Sender<()>),
}

enum CallPhase {
    Incoming {
        offer_sdp: String,
    },
    Dialing {
        pending: Box<PendingOffer>,
        /// `None` while early media holds it.
        lease: Option<PortLease>,
        port: u16,
        local_sdp: String,
        early: Option<Box<EarlyMedia>>,
    },
    Established {
        local_sdp: String,
        media: Option<ActiveMedia>,
        audio_ready: Option<CallAudio>,
    },
}

/// Audio the far end sends before it answers.
struct EarlyMedia {
    media: ActiveMedia,
    negotiated: Negotiated,
    audio_ready: Option<CallAudio>,
}

struct TrackedCall {
    info: CallInfo,
    sip_call: SipCallId,
    phase: CallPhase,
    pending_reinvite_is_hold: Option<bool>,
}

/// Exportable, cloneable handle to a running Aria SIP + SRTP voice client.
#[derive(Clone)]
pub struct AriaClient {
    ctl: mpsc::Sender<ActorCmd>,
    events: broadcast::Sender<ClientEvent>,
    media: MediaConfig,
    /// `media.public_ip` was picked from the interfaces, not configured.
    auto_media_ip: bool,
}

impl AriaClient {
    /// Starts the SIP stack, binds configured listeners, and spawns the background actor.
    ///
    /// # Errors
    /// Returns [`ClientError::InvalidConfig`] if `rtp_ports` or `media_ip` is unusable,
    /// or [`ClientError::Sip`] if listener sockets fail to bind.
    pub async fn start(cfg: ClientConfig) -> Result<Self, ClientError> {
        let media_ip = cfg.media_ip.unwrap_or_else(default_media_ip);
        let ports = PortPool::new(cfg.rtp_ports.0, cfg.rtp_ports.1)
            .map_err(|e| ClientError::InvalidConfig(e.to_string()))?;
        let listeners: Vec<Listener> = cfg
            .listeners
            .iter()
            .map(|l| Listener {
                transport: l.transport.into(),
                addr: l.addr,
            })
            .collect();
        let mut stack_cfg = StackConfig::new(&cfg.user_agent, listeners);
        if cfg.keepalive_secs > 0 {
            stack_cfg.keepalive = Duration::from_secs(cfg.keepalive_secs);
        }
        let seed = os_seed().map_err(|e| ClientError::Sip(e.to_string()))?;
        let stack = SipStack::new(stack_cfg, seed);
        let (runtime, sip_events, sip_handle) = SipRuntime::bind(stack, TlsConfig::webpki())
            .await
            .map_err(|e| ClientError::Sip(e.to_string()))?;
        tokio::spawn(runtime.run());

        let (ctl_tx, ctl_rx) = mpsc::channel(128);
        let (events_tx, _) = broadcast::channel(256);
        let (dtmf_tx, dtmf_rx) = mpsc::unbounded_channel();
        let media = MediaConfig {
            public_ip: media_ip,
            ports,
            jitter: JitterTargets::default(),
            apm: cfg.apm.into(),
            srtp: cfg.srtp.into(),
        };
        let actor = Actor {
            sip: sip_handle,
            media: media.clone(),
            events: events_tx.clone(),
            dtmf_tx,
            accounts_by_id: HashMap::new(),
            accounts_by_sip: HashMap::new(),
            clear_accounts: HashSet::new(),
            calls: HashMap::new(),
            calls_by_sip: HashMap::new(),
            next_account: 1,
            next_call: 1,
        };
        tokio::spawn(actor.run(ctl_rx, sip_events, dtmf_rx));
        Ok(Self {
            ctl: ctl_tx,
            events: events_tx,
            media,
            auto_media_ip: cfg.media_ip.is_none(),
        })
    }

    /// Subscribes to asynchronous [`ClientEvent`] updates.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ClientEvent> {
        self.events.subscribe()
    }

    async fn ask<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<T>) -> ActorCmd,
    ) -> Result<T, ClientError> {
        let (tx, rx) = oneshot::channel();
        self.ctl
            .send(make(tx))
            .await
            .map_err(|_| ClientError::Closed)?;
        rx.await.map_err(|_| ClientError::Closed)
    }

    /// Registers a SIP account with its PBX or outbound proxy.
    ///
    /// # Errors
    /// Returns [`ClientError::InvalidConfig`] on invalid URIs, CIDRs, or PEM roots,
    /// or [`ClientError::Sip`] if resolution or registration setup fails.
    pub async fn register(&self, spec: AccountSpec) -> Result<u64, ClientError> {
        self.ask(|tx| ActorCmd::Register(Box::new(spec), tx))
            .await?
    }

    /// Unregisters and removes an account.
    ///
    /// # Errors
    /// Returns [`ClientError::InvalidState`] if `account_id` is unknown.
    pub async fn unregister(&self, account_id: u64) -> Result<(), ClientError> {
        self.ask(|tx| ActorCmd::Unregister(account_id, tx)).await?
    }

    /// Places an outbound call to `target` (e.g. `sip:1002@venue.ariaroute.com`).
    ///
    /// # Errors
    /// Returns [`ClientError::InvalidState`] if `account_id` is unknown, or
    /// [`ClientError::Media`] / [`ClientError::Sip`] if offer/INVITE creation fails.
    pub async fn dial(&self, account_id: u64, target: &str) -> Result<u64, ClientError> {
        self.ask(|reply| ActorCmd::Dial {
            account_id,
            target: target.to_owned(),
            reply,
        })
        .await?
    }

    /// Answers an incoming call and starts bidirectional SRTP/RTP media.
    ///
    /// # Errors
    /// Fails if the call is not incoming or SDP/media negotiation fails.
    pub async fn answer(&self, call_id: u64) -> Result<(), ClientError> {
        self.ask(|tx| ActorCmd::Answer(call_id, tx)).await?
    }

    /// Answers an SDP `offer` that arrived outside this client's SIP stack (from a push
    /// gateway that holds the dialog) and starts its media. No account needs to be
    /// registered. Send [`ExternalCall::local_sdp`] back as the answer; the call is not
    /// part of [`AriaClient::calls`] or the event stream.
    ///
    /// # Errors
    /// Returns [`ClientError::Media`] if no port is free or the offer cannot be answered.
    pub async fn answer_offer(
        &self,
        offer: &str,
    ) -> Result<(ExternalCall, CallAudio), ClientError> {
        let mut media = self.media.clone();
        if self.auto_media_ip {
            // The phone may have changed networks since the client started.
            media.public_ip = default_media_ip();
        }
        ExternalCall::answer(&media, offer).await
    }

    /// Rejects an incoming call with SIP status `code` (e.g. `486` Busy Here, `603` Decline).
    ///
    /// # Errors
    /// Fails if `call_id` is unknown or already established.
    pub async fn decline(&self, call_id: u64, code: u16) -> Result<(), ClientError> {
        self.ask(|tx| ActorCmd::Decline(call_id, code, tx)).await?
    }

    /// Ends a call in whatever state it is (`480`/`CANCEL`/`BYE`).
    ///
    /// # Errors
    /// Fails if `call_id` is unknown or signaling fails.
    pub async fn hangup(&self, call_id: u64) -> Result<(), ClientError> {
        self.ask(|tx| ActorCmd::Hangup(call_id, tx)).await?
    }

    /// Places an established call on hold (`true`) or resumes it (`false`).
    ///
    /// # Errors
    /// Fails if the call is not established or re-INVITE cannot be sent.
    pub async fn set_hold(&self, call_id: u64, hold: bool) -> Result<(), ClientError> {
        self.ask(|tx| ActorCmd::SetHold(call_id, hold, tx)).await?
    }

    /// Mutes or unmutes local outbound microphone audio for a call.
    ///
    /// # Errors
    /// Fails if `call_id` is unknown.
    pub async fn set_mute(&self, call_id: u64, muted: bool) -> Result<(), ClientError> {
        self.ask(|tx| ActorCmd::SetMute(call_id, muted, tx)).await?
    }

    /// Sends one DTMF digit (`0-9`, `*`, `#`, `A-D`) over RFC 4733 (with SIP INFO fallback).
    ///
    /// # Errors
    /// Fails if `call_id` is unknown or the digit is invalid.
    pub async fn send_dtmf(&self, call_id: u64, digit: char) -> Result<(), ClientError> {
        self.ask(|tx| ActorCmd::SendDtmf(call_id, digit, tx))
            .await?
    }

    /// Performs a blind transfer (`REFER`) of `call_id` to `target`.
    ///
    /// # Errors
    /// Fails if `target` is invalid, `call_id` is unknown, or SIP REFER fails.
    pub async fn transfer_blind(&self, call_id: u64, target: &str) -> Result<(), ClientError> {
        self.ask(|tx| ActorCmd::TransferBlind(call_id, target.to_owned(), tx))
            .await?
    }

    /// Performs an attended transfer (`REFER` with `Replaces`) replacing `consult_call_id`.
    ///
    /// # Errors
    /// Fails if either call is unknown, not established, or SIP REFER fails.
    pub async fn transfer_attended(
        &self,
        call_id: u64,
        consult_call_id: u64,
    ) -> Result<(), ClientError> {
        self.ask(|tx| ActorCmd::TransferAttended(call_id, consult_call_id, tx))
            .await?
    }

    /// Takes ownership of the 16 kHz PCM audio handle for an active call.
    /// Returns `None` if not yet established or already taken.
    pub async fn take_audio(&self, call_id: u64) -> Option<CallAudio> {
        self.ask(|tx| ActorCmd::TakeAudio(call_id, tx))
            .await
            .ok()
            .flatten()
    }

    /// Returns a snapshot of all current calls tracked by the client.
    #[must_use]
    pub async fn calls(&self) -> Vec<CallInfo> {
        self.ask(ActorCmd::Snapshot).await.unwrap_or_default()
    }

    /// Unregisters accounts gracefully and shuts down the SIP runtime.
    ///
    /// # Errors
    /// Returns [`ClientError::Closed`] if already stopped.
    pub async fn shutdown(&self) -> Result<(), ClientError> {
        self.ask(ActorCmd::Shutdown).await
    }
}

struct Actor {
    sip: SipHandle,
    media: MediaConfig,
    events: broadcast::Sender<ClientEvent>,
    dtmf_tx: mpsc::UnboundedSender<(SipCallId, char)>,
    accounts_by_id: HashMap<u64, SipAccountId>,
    accounts_by_sip: HashMap<SipAccountId, u64>,
    /// Accounts whose signaling is not encrypted, so that no key may travel in it.
    clear_accounts: HashSet<u64>,
    calls: HashMap<u64, TrackedCall>,
    calls_by_sip: HashMap<SipCallId, u64>,
    next_account: u64,
    next_call: u64,
}

impl Actor {
    async fn run(
        mut self,
        mut ctl: mpsc::Receiver<ActorCmd>,
        mut sip_events: mpsc::Receiver<SipEvent>,
        mut dtmf_rx: mpsc::UnboundedReceiver<(SipCallId, char)>,
    ) {
        loop {
            tokio::select! {
                cmd = ctl.recv() => {
                    let Some(cmd) = cmd else { break };
                    if self.handle_cmd(cmd).await {
                        break;
                    }
                }
                ev = sip_events.recv() => {
                    let Some(ev) = ev else { break };
                    self.handle_sip_event(ev).await;
                }
                dtmf = dtmf_rx.recv() => {
                    if let Some((sip_call, digit)) = dtmf
                        && let Some(&call_id) = self.calls_by_sip.get(&sip_call)
                    {
                        self.emit(ClientEvent::DtmfReceived { call_id, digit });
                    }
                }
            }
        }
    }

    fn emit(&self, event: ClientEvent) {
        let _ = self.events.send(event);
    }

    async fn handle_cmd(&mut self, cmd: ActorCmd) -> bool {
        match cmd {
            ActorCmd::Register(spec, reply) => {
                let _ = reply.send(self.register_account(*spec).await);
            }
            ActorCmd::Unregister(id, reply) => {
                let _ = reply.send(self.unregister_account(id).await);
            }
            ActorCmd::Dial {
                account_id,
                target,
                reply,
            } => {
                let _ = reply.send(self.place_call(account_id, &target).await);
            }
            ActorCmd::Answer(call_id, reply) => {
                let _ = reply.send(self.answer_call(call_id).await);
            }
            ActorCmd::Decline(call_id, code, reply) => {
                let _ = reply.send(self.decline_call(call_id, code).await);
            }
            ActorCmd::Hangup(call_id, reply) => {
                let _ = reply.send(self.hangup_call(call_id).await);
            }
            ActorCmd::SetHold(call_id, hold, reply) => {
                let _ = reply.send(self.set_hold(call_id, hold).await);
            }
            ActorCmd::SetMute(call_id, muted, reply) => {
                let _ = reply.send(self.set_mute(call_id, muted));
            }
            ActorCmd::SendDtmf(call_id, digit, reply) => {
                let _ = reply.send(self.send_dtmf(call_id, digit).await);
            }
            ActorCmd::TransferBlind(call_id, target, reply) => {
                let _ = reply.send(self.transfer_call(call_id, &target, None).await);
            }
            ActorCmd::TransferAttended(call_id, consult_id, reply) => {
                let res = self.transfer_attended(call_id, consult_id).await;
                let _ = reply.send(res);
            }
            ActorCmd::TakeAudio(call_id, reply) => {
                let audio = self.take_audio(call_id);
                let _ = reply.send(audio);
            }
            ActorCmd::Snapshot(reply) => {
                let list = self.calls.values().map(|c| c.info.clone()).collect();
                let _ = reply.send(list);
            }
            ActorCmd::Shutdown(reply) => {
                self.shutdown_all().await;
                let _ = reply.send(());
                return true;
            }
        }
        false
    }

    async fn shutdown_all(&mut self) {
        let ids: Vec<u64> = self.calls.keys().copied().collect();
        for id in ids {
            let _ = self.hangup_call(id).await;
        }
        self.sip.drain().await;
    }

    async fn register_account(&mut self, spec: AccountSpec) -> Result<u64, ClientError> {
        let cfg = build_account_config(&spec)?;
        let clear = spec.transport != SipTransport::Tls;
        let sip_id = self
            .sip
            .add_account(cfg)
            .await
            .map_err(|e| ClientError::Sip(e.to_string()))?;
        let id = self.next_account;
        self.next_account += 1;
        self.accounts_by_id.insert(id, sip_id);
        self.accounts_by_sip.insert(sip_id, id);
        if clear {
            self.clear_accounts.insert(id);
        }
        self.emit(ClientEvent::RegistrationChanged {
            account_id: id,
            state: RegistrationState::Registering,
        });
        Ok(id)
    }

    async fn unregister_account(&mut self, account_id: u64) -> Result<(), ClientError> {
        let sip_id = self
            .accounts_by_id
            .get(&account_id)
            .copied()
            .ok_or_else(|| ClientError::InvalidState(format!("unknown account {account_id}")))?;
        self.sip
            .remove_account(sip_id)
            .await
            .map_err(|e| ClientError::Sip(e.to_string()))
    }

    /// The media security for a call on `account_id`.
    fn srtp_policy(&self, account_id: u64) -> SrtpPolicy {
        if self.media.srtp == SrtpPolicy::Preferred && self.clear_accounts.contains(&account_id) {
            SrtpPolicy::Optional
        } else {
            self.media.srtp
        }
    }

    async fn place_call(&mut self, account_id: u64, target: &str) -> Result<u64, ClientError> {
        let sip_account = self
            .accounts_by_id
            .get(&account_id)
            .copied()
            .ok_or_else(|| ClientError::InvalidState(format!("unknown account {account_id}")))?;
        let target_uri =
            Uri::parse(target).map_err(|e| ClientError::InvalidConfig(e.to_string()))?;
        let lease = self
            .media
            .ports
            .lease()
            .map_err(|e| ClientError::Media(e.to_string()))?;
        let mut local = LocalMedia::new(self.media.public_ip, lease.rtp_port());
        local.allow_loopback = self.media.public_ip.is_loopback();
        let (sdp, pending) = offer_sdp(&local, self.srtp_policy(account_id))
            .map_err(|e| ClientError::Media(e.to_string()))?;

        let sip_call = self
            .sip
            .place_call(sip_account, target_uri.clone(), sdp.clone(), Vec::new())
            .await
            .map_err(|e| ClientError::Sip(e.to_string()))?;

        let call_id = self.next_call;
        self.next_call += 1;
        let info = CallInfo {
            call_id,
            account_id,
            direction: CallDirection::Outbound,
            state: CallState::Dialing,
            remote_uri: target_uri.to_string(),
            remote_display: None,
            to_uri: target_uri.to_string(),
            muted: false,
            local_hold: false,
            remote_hold: false,
            progress: CallProgress::None,
            codec: None,
            encrypted: None,
            flow: FlowInfo::default(),
        };
        let tracked = TrackedCall {
            info: info.clone(),
            sip_call,
            phase: CallPhase::Dialing {
                pending: Box::new(pending),
                port: lease.rtp_port(),
                lease: Some(lease),
                local_sdp: sdp,
                early: None,
            },
            pending_reinvite_is_hold: None,
        };
        self.calls.insert(call_id, tracked);
        self.calls_by_sip.insert(sip_call, call_id);
        self.emit(ClientEvent::CallUpdated { call: info });
        Ok(call_id)
    }

    async fn answer_call(&mut self, call_id: u64) -> Result<(), ClientError> {
        let (offer_sdp, account_id) = {
            let call = self
                .calls
                .get(&call_id)
                .ok_or_else(|| ClientError::InvalidState(format!("unknown call {call_id}")))?;
            match &call.phase {
                CallPhase::Incoming { offer_sdp } => (offer_sdp.clone(), call.info.account_id),
                _ => return Err(ClientError::InvalidState("call is not incoming".to_owned())),
            }
        };
        let lease = self
            .media
            .ports
            .lease()
            .map_err(|e| ClientError::Media(e.to_string()))?;
        let mut local = LocalMedia::new(self.media.public_ip, lease.rtp_port());
        local.allow_loopback = self.media.public_ip.is_loopback();
        let (local_sdp, neg) = answer_sdp(&offer_sdp, &local, self.srtp_policy(account_id))
            .map_err(|e| ClientError::Media(e.to_string()))?;
        let media = aria_media::start(neg, lease, &self.media)
            .await
            .map_err(|e| ClientError::Media(e.to_string()))?;

        let sip_call = {
            let call = self
                .calls
                .get(&call_id)
                .ok_or_else(|| ClientError::InvalidState(format!("unknown call {call_id}")))?;
            call.sip_call
        };
        if let Err(err) = self
            .sip
            .command(SipCommand::Answer {
                call: sip_call,
                sdp: local_sdp.clone(),
            })
            .await
        {
            media.stop().await;
            return Err(ClientError::Sip(err.to_string()));
        }
        let dtmf_tx = self.dtmf_tx_for(sip_call);
        let info = {
            let Some(call) = self.calls.get_mut(&call_id) else {
                media.stop().await;
                return Err(ClientError::InvalidState("call ended".to_owned()));
            };
            let muted = Arc::new(AtomicBool::new(call.info.muted));
            let (active, audio) = ActiveMedia::attach(media, muted, dtmf_tx);
            let (codec, encrypted) = active.describe();
            call.info.codec = Some(codec);
            call.info.encrypted = Some(encrypted);
            call.phase = CallPhase::Established {
                local_sdp,
                media: Some(active),
                audio_ready: Some(audio),
            };
            call.info.state = CallState::Active;
            call.info.clone()
        };
        self.emit(ClientEvent::CallUpdated { call: info });
        Ok(())
    }

    fn dtmf_tx_for(&self, sip_call: SipCallId) -> mpsc::UnboundedSender<char> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outer = self.dtmf_tx.clone();
        tokio::spawn(async move {
            while let Some(d) = rx.recv().await {
                if outer.send((sip_call, d)).is_err() {
                    break;
                }
            }
        });
        tx
    }

    async fn decline_call(&mut self, call_id: u64, code: u16) -> Result<(), ClientError> {
        let sip_call = {
            let call = self
                .calls
                .get(&call_id)
                .ok_or_else(|| ClientError::InvalidState(format!("unknown call {call_id}")))?;
            if !matches!(call.phase, CallPhase::Incoming { .. }) {
                return Err(ClientError::InvalidState("call is not incoming".to_owned()));
            }
            call.sip_call
        };
        self.sip
            .command(SipCommand::Reject {
                call: sip_call,
                code,
            })
            .await
            .map_err(|e| ClientError::Sip(e.to_string()))?;
        self.remove_call(call_id, EndReason::LocalHangup).await;
        Ok(())
    }

    async fn hangup_call(&mut self, call_id: u64) -> Result<(), ClientError> {
        let sip_call = self
            .calls
            .get(&call_id)
            .map(|c| c.sip_call)
            .ok_or_else(|| ClientError::InvalidState(format!("unknown call {call_id}")))?;
        let res = self
            .sip
            .command(SipCommand::Hangup {
                call: sip_call,
                headers: Vec::new(),
            })
            .await
            .map_err(|e| ClientError::Sip(e.to_string()));
        if self.calls.contains_key(&call_id) {
            self.remove_call(call_id, EndReason::LocalHangup).await;
        }
        res
    }

    async fn set_hold(&mut self, call_id: u64, hold: bool) -> Result<(), ClientError> {
        let (sip_call, next_sdp) = {
            let call = self
                .calls
                .get_mut(&call_id)
                .ok_or_else(|| ClientError::InvalidState(format!("unknown call {call_id}")))?;
            let CallPhase::Established { local_sdp, .. } = &mut call.phase else {
                return Err(ClientError::InvalidState("call is not active".to_owned()));
            };
            let dir = if hold { "sendonly" } else { "sendrecv" };
            let updated = sdp_with_direction(local_sdp, dir);
            local_sdp.clone_from(&updated);
            call.pending_reinvite_is_hold = Some(hold);
            (call.sip_call, updated)
        };
        let cmd = if hold {
            SipCommand::Hold {
                call: sip_call,
                sdp: next_sdp,
            }
        } else {
            SipCommand::Resume {
                call: sip_call,
                sdp: next_sdp,
            }
        };
        self.sip
            .command(cmd)
            .await
            .map_err(|e| ClientError::Sip(e.to_string()))
    }

    fn set_mute(&mut self, call_id: u64, muted: bool) -> Result<(), ClientError> {
        let info = {
            let call = self
                .calls
                .get_mut(&call_id)
                .ok_or_else(|| ClientError::InvalidState(format!("unknown call {call_id}")))?;
            call.info.muted = muted;
            if let CallPhase::Established {
                media: Some(active),
                ..
            } = &call.phase
            {
                active.set_muted(muted);
            }
            call.info.clone()
        };
        self.emit(ClientEvent::CallUpdated { call: info });
        Ok(())
    }

    async fn send_dtmf(&mut self, call_id: u64, digit: char) -> Result<(), ClientError> {
        let call = self
            .calls
            .get(&call_id)
            .ok_or_else(|| ClientError::InvalidState(format!("unknown call {call_id}")))?;
        if let CallPhase::Established {
            media: Some(active),
            ..
        } = &call.phase
            && active.send_dtmf(digit).is_ok()
        {
            return Ok(());
        }
        self.sip
            .command(SipCommand::InfoDtmf {
                call: call.sip_call,
                digit,
            })
            .await
            .map_err(|e| ClientError::Sip(e.to_string()))
    }

    async fn transfer_attended(
        &mut self,
        call_id: u64,
        consult_call_id: u64,
    ) -> Result<(), ClientError> {
        let consult = self
            .calls
            .get(&consult_call_id)
            .ok_or_else(|| ClientError::InvalidState("unknown consult call".to_owned()))?;
        let target = consult.info.remote_uri.clone();
        let sip_consult = consult.sip_call;
        self.transfer_call(call_id, &target, Some(sip_consult))
            .await
    }

    async fn transfer_call(
        &mut self,
        call_id: u64,
        target: &str,
        replaces: Option<SipCallId>,
    ) -> Result<(), ClientError> {
        let sip_call = self
            .calls
            .get(&call_id)
            .map(|c| c.sip_call)
            .ok_or_else(|| ClientError::InvalidState(format!("unknown call {call_id}")))?;
        let uri = Uri::parse(target).map_err(|e| ClientError::InvalidConfig(e.to_string()))?;
        self.sip
            .command(SipCommand::Refer {
                call: sip_call,
                target: uri,
                replaces,
            })
            .await
            .map_err(|e| ClientError::Sip(e.to_string()))
    }

    fn take_audio(&mut self, call_id: u64) -> Option<CallAudio> {
        let call = self.calls.get_mut(&call_id)?;
        match &mut call.phase {
            CallPhase::Established { audio_ready, .. } => audio_ready.take(),
            CallPhase::Dialing {
                early: Some(early), ..
            } => early.audio_ready.take(),
            _ => None,
        }
    }

    async fn remove_call(&mut self, call_id: u64, reason: EndReason) {
        if let Some(call) = self.calls.remove(&call_id) {
            self.calls_by_sip.remove(&call.sip_call);
            match call.phase {
                CallPhase::Established {
                    media: Some(active),
                    ..
                } => active.stop().await,
                CallPhase::Dialing {
                    early: Some(early), ..
                } => early.media.stop().await,
                _ => {}
            }
            self.emit(ClientEvent::CallEnded { call_id, reason });
        }
    }

    async fn handle_sip_event(&mut self, event: SipEvent) {
        match event {
            SipEvent::Registered { account, expires } => {
                if let Some(&id) = self.accounts_by_sip.get(&account) {
                    self.emit(ClientEvent::RegistrationChanged {
                        account_id: id,
                        state: RegistrationState::Registered {
                            expires_secs: expires,
                        },
                    });
                }
            }
            SipEvent::RegistrationFailed { account, reason } => {
                if let Some(&id) = self.accounts_by_sip.get(&account) {
                    self.emit(ClientEvent::RegistrationChanged {
                        account_id: id,
                        state: RegistrationState::Failed {
                            reason: format_reg_failure(reason),
                        },
                    });
                }
            }
            SipEvent::Unregistered { account } => {
                if let Some(id) = self.accounts_by_sip.remove(&account) {
                    self.accounts_by_id.remove(&id);
                    self.clear_accounts.remove(&id);
                    self.emit(ClientEvent::RegistrationChanged {
                        account_id: id,
                        state: RegistrationState::Unregistered,
                    });
                }
            }
            SipEvent::Incoming {
                call,
                account,
                info,
            } => {
                self.on_incoming(call, account, *info);
            }
            SipEvent::Progress { call, sdp, .. } => {
                self.on_progress(call, sdp.as_deref()).await;
            }
            SipEvent::Answered { call, sdp } => {
                self.on_answered(call, &sdp).await;
            }
            SipEvent::ReInvite { call, sdp } => {
                self.on_reinvite(call, &sdp).await;
            }
            SipEvent::ReInviteRefused { call, .. } => {
                if let Some(&call_id) = self.calls_by_sip.get(&call)
                    && let Some(tracked) = self.calls.get_mut(&call_id)
                {
                    tracked.pending_reinvite_is_hold = None;
                }
            }
            SipEvent::Cancelled { call } => {
                if let Some(&call_id) = self.calls_by_sip.get(&call) {
                    self.remove_call(call_id, EndReason::RemoteHangup).await;
                }
            }
            SipEvent::Ended { call, reason } => {
                if let Some(&call_id) = self.calls_by_sip.get(&call) {
                    self.remove_call(call_id, EndReason::from(reason)).await;
                }
            }
            SipEvent::ReferProgress { call, status } => {
                if let Some(&call_id) = self.calls_by_sip.get(&call) {
                    self.emit(ClientEvent::TransferProgress { call_id, status });
                }
            }
            SipEvent::ReferRefused { call, status } => {
                if let Some(&call_id) = self.calls_by_sip.get(&call) {
                    self.emit(ClientEvent::TransferRefused { call_id, status });
                }
            }
            SipEvent::Dtmf { call, digit } => {
                if let Some(&call_id) = self.calls_by_sip.get(&call) {
                    self.emit(ClientEvent::DtmfReceived { call_id, digit });
                }
            }
            SipEvent::OptionsFailed { .. } => {
                self.emit(ClientEvent::Error {
                    message: "PBX keepalive OPTIONS failed".to_owned(),
                });
            }
            SipEvent::RequestFailed { call, method } => {
                let id = self.calls_by_sip.get(&call).copied();
                self.emit(ClientEvent::Error {
                    message: match id {
                        Some(call_id) => format!("call {call_id}: {method} failed"),
                        None => format!("{method} request failed"),
                    },
                });
            }
            SipEvent::Dialing { .. } | SipEvent::ReferAccepted { .. } => {}
        }
    }

    fn on_incoming(
        &mut self,
        sip_call: SipCallId,
        sip_account: SipAccountId,
        invite: aria_sip::InviteInfo,
    ) {
        let Some(&account_id) = self.accounts_by_sip.get(&sip_account) else {
            return;
        };
        let call_id = self.next_call;
        self.next_call += 1;
        let flow = flow_from_headers(&invite.flow);
        let info = CallInfo {
            call_id,
            account_id,
            direction: CallDirection::Inbound,
            state: CallState::Incoming,
            remote_uri: invite.from_uri,
            remote_display: invite.from_display,
            to_uri: invite.to_uri,
            muted: false,
            local_hold: false,
            remote_hold: false,
            progress: CallProgress::None,
            codec: None,
            encrypted: None,
            flow,
        };
        let tracked = TrackedCall {
            info: info.clone(),
            sip_call,
            phase: CallPhase::Incoming {
                offer_sdp: invite.sdp,
            },
            pending_reinvite_is_hold: None,
        };
        self.calls.insert(call_id, tracked);
        self.calls_by_sip.insert(sip_call, call_id);
        self.emit(ClientEvent::IncomingCall { call: info });
    }

    /// The far end rings, or already sends audio.
    async fn on_progress(&mut self, sip_call: SipCallId, sdp: Option<&str>) {
        let Some(&call_id) = self.calls_by_sip.get(&sip_call) else {
            return;
        };
        let audio = match sdp {
            // An answer that sends nothing is no more than ringing.
            Some(sdp) if !matches!(sdp_direction(sdp), "inactive" | "recvonly") => {
                self.start_early(call_id, sip_call, sdp).await
            }
            _ => false,
        };
        let Some(call) = self.calls.get_mut(&call_id) else {
            return;
        };
        let CallPhase::Dialing { early, .. } = &call.phase else {
            return;
        };
        let progress = if early.is_some() {
            CallProgress::EarlyMedia
        } else {
            CallProgress::Ringing
        };
        if !audio && call.info.progress == progress {
            return;
        }
        let described = early.as_ref().map(|e| e.media.describe());
        call.info.progress = progress;
        call.info.codec = described.map(|(codec, _)| codec);
        call.info.encrypted = described.map(|(_, encrypted)| encrypted);
        let info = call.info.clone();
        self.emit(ClientEvent::CallUpdated { call: info });
    }

    /// Starts the audio of a provisional answer, muted this way until the call is
    /// answered. Returns whether it started; if it cannot, the call goes on without.
    async fn start_early(&mut self, call_id: u64, sip_call: SipCallId, sdp: &str) -> bool {
        let Some(call) = self.calls.get_mut(&call_id) else {
            return false;
        };
        let CallPhase::Dialing {
            pending,
            lease,
            port,
            early,
            ..
        } = &mut call.phase
        else {
            return false;
        };
        let negotiated = match accept_answer((**pending).clone(), sdp) {
            Ok(negotiated) => negotiated,
            Err(e) => {
                tracing::debug!(error = %e, "early media not usable");
                return false;
            }
        };
        if early.as_ref().is_some_and(|e| e.negotiated == negotiated) {
            return false;
        }
        // Another phone or an announcement took over: its audio replaces the first.
        if let Some(old) = early.take() {
            old.media.stop().await;
        }
        let Some(lease) = lease.take().or_else(|| self.media.ports.lease_port(*port)) else {
            return false;
        };
        let media = match aria_media::start(negotiated.clone(), lease, &self.media).await {
            Ok(media) => media,
            Err(e) => {
                tracing::debug!(error = %e, "early media did not start");
                return false;
            }
        };
        let muted = Arc::new(AtomicBool::new(true));
        let dtmf_tx = self.dtmf_tx_for(sip_call);
        let (media, audio) = ActiveMedia::attach(media, muted, dtmf_tx);
        if let Some(call) = self.calls.get_mut(&call_id)
            && let CallPhase::Dialing { early, .. } = &mut call.phase
        {
            *early = Some(Box::new(EarlyMedia {
                media,
                negotiated,
                audio_ready: Some(audio),
            }));
            return true;
        }
        media.stop().await;
        false
    }

    /// The media of an answered call: its early media going on, or new media.
    async fn open_media(
        &self,
        pending: PendingOffer,
        sdp: &str,
        (lease, port): (Option<PortLease>, u16),
        early: Option<Box<EarlyMedia>>,
        dtmf_tx: mpsc::UnboundedSender<char>,
    ) -> Result<(ActiveMedia, Option<CallAudio>), String> {
        let answer = accept_answer(pending, sdp).map_err(|e| e.to_string());
        if let Some(early) = early {
            // A 200 may leave out the answer its provisional response gave.
            if sdp.is_empty() || answer.as_ref().is_ok_and(|n| *n == early.negotiated) {
                return Ok((early.media, early.audio_ready));
            }
            early.media.stop().await;
        }
        let negotiated = answer?;
        let lease = lease
            .or_else(|| self.media.ports.lease_port(port))
            .ok_or("its RTP port was taken")?;
        let media = aria_media::start(negotiated, lease, &self.media)
            .await
            .map_err(|e| e.to_string())?;
        let muted = Arc::new(AtomicBool::new(true));
        let (active, audio) = ActiveMedia::attach(media, muted, dtmf_tx);
        Ok((active, Some(audio)))
    }

    async fn on_answered(&mut self, sip_call: SipCallId, sdp: &str) {
        let Some(&call_id) = self.calls_by_sip.get(&sip_call) else {
            return;
        };
        let Some(call) = self.calls.get_mut(&call_id) else {
            return;
        };
        if let Some(hold) = call.pending_reinvite_is_hold.take() {
            call.info.local_hold = hold;
            call.info.state = call_state_of(&call.info);
            let info = call.info.clone();
            self.emit(ClientEvent::CallUpdated { call: info });
            return;
        }
        let dummy = TrackedCall {
            info: call.info.clone(),
            sip_call,
            phase: CallPhase::Incoming {
                offer_sdp: String::new(),
            },
            pending_reinvite_is_hold: None,
        };
        let prev = std::mem::replace(call, dummy);
        let CallPhase::Dialing {
            pending,
            lease,
            port,
            local_sdp,
            early,
        } = prev.phase
        else {
            *call = prev;
            return;
        };
        let dtmf_tx = self.dtmf_tx_for(sip_call);
        let started = self
            .open_media(*pending, sdp, (lease, port), early, dtmf_tx)
            .await;
        let (active, audio_ready) = match started {
            Ok(m) => m,
            Err(msg) => {
                self.emit(ClientEvent::Error {
                    message: format!("outbound media failed: {msg}"),
                });
                let _ = self
                    .sip
                    .command(SipCommand::Hangup {
                        call: sip_call,
                        headers: Vec::new(),
                    })
                    .await;
                self.remove_call(call_id, EndReason::MediaFailed).await;
                return;
            }
        };
        let Some(call) = self.calls.get_mut(&call_id) else {
            active.stop().await;
            return;
        };
        active.set_muted(call.info.muted);
        let (codec, encrypted) = active.describe();
        call.info.codec = Some(codec);
        call.info.encrypted = Some(encrypted);
        call.info.progress = CallProgress::None;
        call.phase = CallPhase::Established {
            local_sdp,
            media: Some(active),
            audio_ready,
        };
        call.info.state = CallState::Active;
        let info = call.info.clone();
        self.emit(ClientEvent::CallUpdated { call: info });
    }

    async fn on_reinvite(&mut self, sip_call: SipCallId, offer_sdp: &str) {
        let Some(&call_id) = self.calls_by_sip.get(&sip_call) else {
            return;
        };
        let remote_dir = sdp_direction(offer_sdp);
        let answer_dir = answer_direction_for(remote_dir);
        let remote_hold = matches!(remote_dir, "sendonly" | "inactive");

        let answer_sdp = {
            let Some(call) = self.calls.get_mut(&call_id) else {
                return;
            };
            let CallPhase::Established { local_sdp, .. } = &mut call.phase else {
                let _ = self
                    .sip
                    .command(SipCommand::Reject {
                        call: sip_call,
                        code: 488,
                    })
                    .await;
                return;
            };
            let next = sdp_with_direction(local_sdp, answer_dir);
            local_sdp.clone_from(&next);
            call.info.remote_hold = remote_hold;
            call.info.state = call_state_of(&call.info);
            next
        };

        let _ = self
            .sip
            .command(SipCommand::Answer {
                call: sip_call,
                sdp: answer_sdp,
            })
            .await;
        if let Some(call) = self.calls.get(&call_id) {
            self.emit(ClientEvent::CallUpdated {
                call: call.info.clone(),
            });
        }
    }
}

fn call_state_of(info: &CallInfo) -> CallState {
    if info.local_hold || info.remote_hold {
        CallState::Held
    } else {
        CallState::Active
    }
}

fn flow_from_headers(flow: &aria_sip::FlowHeaders) -> FlowInfo {
    let caller_name = flow
        .caller_lookup
        .as_ref()
        .and_then(|v| v.get("display_name").or_else(|| v.get("name")))
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let collected_digits = flow.vars.get("collected_digits").cloned();
    FlowInfo {
        caller_name,
        collected_digits,
        variables: flow.vars.clone(),
    }
}

fn format_reg_failure(failure: RegFailure) -> String {
    match failure {
        RegFailure::AuthRejected => "auth_rejected".to_owned(),
        RegFailure::Rejected { status } => format!("rejected:{status}"),
        RegFailure::Timeout => "timeout".to_owned(),
        RegFailure::Transport => "transport".to_owned(),
        RegFailure::BadConfig => "bad_config".to_owned(),
    }
}

fn build_account_config(spec: &AccountSpec) -> Result<AccountConfig, ClientError> {
    let registrar = Uri::parse(&spec.registrar)
        .map_err(|e| ClientError::InvalidConfig(format!("registrar URI: {e}")))?;
    let outbound_proxy = spec
        .outbound_proxy
        .as_deref()
        .map(Uri::parse)
        .transpose()
        .map_err(|e| ClientError::InvalidConfig(format!("outbound_proxy URI: {e}")))?;
    let trusted_sources = spec
        .trusted_sources
        .iter()
        .map(|s| IpNet::parse(s))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ClientError::InvalidConfig(format!("trusted_sources: {e}")))?;
    let tls_roots = parse_ca_pem(spec.ca_pem.as_deref())?;
    let hop = outbound_proxy.as_ref().unwrap_or(&registrar);
    let transport: aria_sip::Transport = spec.transport.into();
    let next_hop = hop
        .ip()
        .map(|ip| std::net::SocketAddr::new(ip, hop.port.unwrap_or(default_port(transport))));

    Ok(AccountConfig {
        venue: spec.label.clone(),
        registrar,
        user: spec.user.clone(),
        password: Secret::new(&spec.password),
        transport,
        outbound_proxy,
        expires: spec.expires_secs.max(60),
        trusted_sources,
        next_hop,
        server_name: None,
        pbx: spec.pbx.into(),
        tls_roots,
    })
}

fn default_port(t: aria_sip::Transport) -> u16 {
    match t {
        aria_sip::Transport::Tls => 5061,
        aria_sip::Transport::Tcp | aria_sip::Transport::Udp => 5060,
    }
}

fn parse_ca_pem(pem: Option<&str>) -> Result<Option<TrustRoots>, ClientError> {
    let Some(pem) = pem else {
        return Ok(None);
    };
    let certs = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ClientError::InvalidConfig(format!("invalid CA PEM: {e}")))?;
    if certs.is_empty() {
        return Err(ClientError::InvalidConfig(
            "CA PEM contained no certificates".to_owned(),
        ));
    }
    TrustRoots::new(certs)
        .map(Some)
        .map_err(|e| ClientError::InvalidConfig(format!("unusable CA certificate: {e}")))
}

fn default_media_ip() -> IpAddr {
    if_addrs::get_if_addrs()
        .ok()
        .and_then(|ifaces| {
            ifaces
                .into_iter()
                .map(|i| i.ip())
                .find(|ip| ip.is_ipv4() && !ip.is_loopback() && !ip.is_unspecified())
        })
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}
