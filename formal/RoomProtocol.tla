---------------------------- MODULE RoomProtocol ----------------------------
(***************************************************************************)
(* Host authority, host transfer and playback ordering in a Cider Together *)
(* room.                                                                   *)
(*                                                                         *)
(* The network is a set of messages that never shrinks: a message can be   *)
(* delivered late, out of order, more than once, or never.  `src' is the   *)
(* signed author.  `via' is the peer that forwarded the copy; gossipsub    *)
(* reports both, and version 1.2.0 trusted the wrong one.                  *)
(*                                                                         *)
(* Code: cider-core/src/sync/state.rs (`accept_transfer', `catch_up',      *)
(* `SeqFilter') and cider-core/src/ffi/handlers.rs.                *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Peers,      \* honest members of the room
    Evil,       \* a member that sends whatever it likes, under its own name
    Creator,    \* the peer that created the room
    MaxTerm,    \* bound on the number of host transfers
    MaxRev,     \* bound on playback revisions per host
    TrustVia,   \* TRUE = 1.2.0: the forwarder is taken for the author
    PinHost,    \* FALSE = 1.2.0: a RoomState naming its own sender is accepted
    UseTerms,   \* FALSE = 1.2.0: transfers carry no term
    UseSeq      \* FALSE = 1.2.0: playback is applied in arrival order

VARIABLES
    host,       \* host[p]: who p believes is the host
    term,       \* term[p]: number of transfers p has applied
    pending,    \* pending[p]: transfers that arrived before their predecessor
    applied,    \* applied[p][h]: last playback revision of h that p applied
    rolled,     \* TRUE once somebody applied an older revision after a newer one
    duped,      \* TRUE once somebody obeyed playback written by Evil
    rev,        \* rev[p]: last revision p published as a host
    net,        \* every message ever sent
    chain       \* chain[t]: the legitimate host of term t (history variable)

vars == <<host, term, pending, applied, rolled, duped, rev, net, chain>>

All == Peers \cup {Evil}
None == "none"

Transfer(s, to, k) == [type |-> "transfer", src |-> s, to |-> to, n |-> k]
State(s, h, k)     == [type |-> "state",    src |-> s, to |-> h,  n |-> k]
Play(s, r)         == [type |-> "play",     src |-> s, to |-> s,  n |-> r]

(* Evil always claims the room for itself: the guards never look at the target. *)
EvilMsgs == {Transfer(Evil, Evil, t) : t \in 1..MaxTerm}
       \cup {State(Evil, Evil, 0)}
       \cup {Play(Evil, r)         : r \in 1..MaxRev}

Init ==
    /\ host    = [p \in Peers |-> Creator]
    /\ term    = [p \in Peers |-> 0]
    /\ pending = [p \in Peers |-> {}]
    /\ applied = [p \in Peers |-> [h \in All |-> 0]]
    /\ rolled  = FALSE
    /\ duped   = FALSE
    /\ rev     = [p \in Peers |-> 0]
    /\ net     = EvilMsgs
    /\ chain   = [t \in 0..MaxTerm |-> IF t = 0 THEN Creator ELSE None]

(* Who the receiver thinks wrote the message. *)
Authors(m) == IF TrustVia THEN All ELSE {m.src}

(* Apply the transfer and any buffered ones that now connect to it. *)
RECURSIVE Settle(_, _, _)
Settle(h, t, buf) ==
    LET next == {m \in buf : m.src = h /\ m.n = t + 1}
    IN IF next = {} THEN [host |-> h, term |-> t]
       ELSE LET m == CHOOSE x \in next : TRUE
            IN Settle(m.to, t + 1, buf)

-----------------------------------------------------------------------------
(* Actions of a host *)

HandOver(p, q) ==
    /\ host[p] = p /\ q # p /\ term[p] < MaxTerm
    /\ host' = [host EXCEPT ![p] = q]
    /\ term' = [term EXCEPT ![p] = @ + 1]
    /\ net'  = net \cup {Transfer(p, q, term[p] + 1)}
    /\ chain' = [chain EXCEPT ![term[p] + 1] = q]
    /\ UNCHANGED <<pending, applied, rolled, duped, rev>>

Publish(p) ==
    /\ host[p] = p /\ rev[p] < MaxRev
    /\ rev' = [rev EXCEPT ![p] = @ + 1]
    /\ net' = net \cup {Play(p, rev[p] + 1), State(p, p, term[p])}
    /\ UNCHANGED <<host, term, pending, applied, rolled, duped, chain>>

-----------------------------------------------------------------------------
(* Message handlers *)

OnTransfer(p, m, from) ==
    /\ m.type = "transfer"
    /\ IF UseTerms
       THEN LET buf == IF m.n > term[p] THEN pending[p] \cup {m} ELSE pending[p]
                s   == Settle(host[p], term[p], buf)
            IN /\ host' = [host EXCEPT ![p] = s.host]
               /\ term' = [term EXCEPT ![p] = s.term]
               /\ pending' = [pending EXCEPT ![p] = {x \in buf : x.n > s.term}]
       ELSE /\ from = host[p]
            /\ host' = [host EXCEPT ![p] = m.to]
            /\ UNCHANGED <<term, pending>>
    /\ UNCHANGED <<applied, rolled, duped, rev, net, chain>>

(* The host's own RoomState tells a peer that missed transfers away from it
   and back how far the terms are. *)
CatchUp(p, m, from) ==
    /\ m.type = "state" /\ host[p] # p
    /\ PinHost /\ UseTerms /\ from = host[p] /\ m.to = host[p] /\ m.n > term[p]
    /\ LET s == Settle(host[p], m.n, pending[p])
       IN /\ host' = [host EXCEPT ![p] = s.host]
          /\ term' = [term EXCEPT ![p] = s.term]
          /\ pending' = [pending EXCEPT ![p] = {x \in @ : x.n > s.term}]
    /\ UNCHANGED <<applied, rolled, duped, rev, net, chain>>

(* A RoomState only ever changes the host in 1.2.0. *)
OnState(p, m, from) ==
    /\ m.type = "state" /\ host[p] # p
    /\ ~PinHost /\ from = m.to
    /\ host' = [host EXCEPT ![p] = m.to]
    /\ UNCHANGED <<term, pending, applied, rolled, duped, rev, net, chain>>

OnPlay(p, m, from) ==
    /\ m.type = "play" /\ host[p] # p /\ from = host[p]
    /\ UseSeq => m.n > applied[p][m.src]
    /\ rolled' = (rolled \/ m.n < applied[p][m.src])
    /\ duped'  = (duped \/ m.src = Evil)
    /\ applied' = [applied EXCEPT ![p][m.src] = m.n]
    /\ UNCHANGED <<host, term, pending, rev, net, chain>>

Receive(p) == \E m \in net : m.src # p /\ \E from \in Authors(m) :
                 OnTransfer(p, m, from) \/ OnState(p, m, from)
                 \/ CatchUp(p, m, from) \/ OnPlay(p, m, from)

Next == \E p \in Peers : \/ \E q \in Peers : HandOver(p, q)
                         \/ Publish(p)
                         \/ Receive(p)

Deliver(p, m) == m \in net /\ m.src # p /\ OnTransfer(p, m, m.src)

Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ \A p \in Peers : \A s, q \in Peers : \A t \in 1..MaxTerm :
                        WF_vars(Deliver(p, Transfer(s, q, t)))

-----------------------------------------------------------------------------
(* Properties *)

(* Everybody's host was put there by a legitimate chain of transfers. *)
Authority == \A p \in Peers : host[p] = chain[term[p]]

(* Never two hosts for one term. *)
OneHostPerTerm ==
    \A p, q \in Peers : term[p] = term[q] => host[p] = host[q]

(* Playback never goes back to an older state of the same host. *)
PlaybackInOrder == ~rolled

(* Nobody obeys playback written by somebody who was never host. *)
OnlyHostsObeyed == ~duped

(* Once transfers stop and messages get through, everybody agrees. *)
Agreement == \A p, q \in Peers : host[p] = host[q]
Converges == <>[]Agreement
=============================================================================
