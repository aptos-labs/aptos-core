spec aptos_framework::chunky_dkg {

    spec initialize(aptos_framework: &signer) {
        use std::signer;
        let aptos_framework_addr = signer::address_of(aptos_framework);
        aborts_if aptos_framework_addr != @aptos_framework;
    }

    spec start(
        dealer_epoch: u64,
        chunky_dkg_config: ChunkyDKGConfig,
        dealer_validator_set: vector<ValidatorConsensusInfo>,
        target_validator_set: vector<ValidatorConsensusInfo>,
    ) {
        aborts_if !exists<ChunkyDKGState>(@aptos_framework);
        aborts_if !spec_is_session_started(dealer_epoch)
            && !exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
        ensures spec_is_session_started(dealer_epoch);
        // Invariant "at most one ChunkyDKGStartEvent per epoch": if a session
        // was already started for `dealer_epoch`, state is unchanged.
        ensures old(spec_is_session_started(dealer_epoch))
            ==> global<ChunkyDKGState>(@aptos_framework)
                == old(global<ChunkyDKGState>(@aptos_framework));
        emits ChunkyDKGStartEvent {
            start_time_us: timestamp::spec_now_microseconds(),
            session_metadata: ChunkyDKGSessionMetadata {
                dealer_epoch,
                chunky_dkg_config,
                dealer_validator_set,
                target_validator_set
            }
        } if !old(spec_is_session_started(dealer_epoch));
    }

    spec last_completed_session(): Option<ChunkyDKGSessionState> {
        pragma opaque;
        aborts_if false;
        ensures result == if (exists<ChunkyDKGState>(@aptos_framework)) {
            global<ChunkyDKGState>(@aptos_framework).last_completed
        } else {
            option::spec_none()
        };
    }

    spec is_session_started(epoch: u64): bool {
        pragma opaque;
        aborts_if false;
        ensures result == spec_is_session_started(epoch);
    }

    /// A session has been started for `epoch` iff either the in-progress or
    /// the last-completed session on chain has `dealer_epoch == epoch`.
    spec fun spec_is_session_started(epoch: u64): bool {
        exists<ChunkyDKGState>(@aptos_framework) && (
            (option::is_some(global<ChunkyDKGState>(@aptos_framework).in_progress)
             && option::borrow(global<ChunkyDKGState>(@aptos_framework).in_progress)
                    .metadata.dealer_epoch == epoch)
            || (option::is_some(global<ChunkyDKGState>(@aptos_framework).last_completed)
                && option::borrow(global<ChunkyDKGState>(@aptos_framework).last_completed)
                       .metadata.dealer_epoch == epoch)
        )
    }

    spec finish(aggregated_subtranscript: vector<u8>) {
        use std::option;
        requires exists<ChunkyDKGState>(@aptos_framework);
        requires option::is_some(global<ChunkyDKGState>(@aptos_framework).in_progress);
        aborts_if false;
    }

    spec try_clear_incomplete_session(fx: &signer) {
        use std::signer;
        pragma opaque;
        let addr = signer::address_of(fx);
        aborts_if addr != @aptos_framework;
        modifies global<ChunkyDKGState>(@aptos_framework);
        ensures exists<ChunkyDKGState>(@aptos_framework) == old(exists<ChunkyDKGState>(@aptos_framework));
        ensures exists<ChunkyDKGState>(@aptos_framework) ==>
            option::is_none(global<ChunkyDKGState>(@aptos_framework).in_progress)
            && global<ChunkyDKGState>(@aptos_framework).last_completed
                == old(global<ChunkyDKGState>(@aptos_framework).last_completed);
    }

    spec incomplete_session(): Option<ChunkyDKGSessionState> {
        pragma opaque;
        aborts_if false;
        ensures result == if (exists<ChunkyDKGState>(@aptos_framework)) {
            global<ChunkyDKGState>(@aptos_framework).in_progress
        } else {
            option::spec_none()
        };
    }

    spec session_dealer_epoch(session: &ChunkyDKGSessionState): u64 {
        aborts_if false;
        ensures result == session.metadata.dealer_epoch;
    }
}
