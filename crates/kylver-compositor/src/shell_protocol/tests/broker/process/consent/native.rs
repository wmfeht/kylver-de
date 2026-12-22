// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;

use kylver_protocol::ipc::broker::scene::PANEL_PROMPT_SECONDS;

use super::*;

impl Fixture {
    fn modal(&self) -> Option<&ShellPanelRecord> {
        self.state
            .shell
            .panels()
            .find(|panel| panel.panel_key == "luau-modal" && panel.role == ServerRole::Modal)
    }

    fn send_prompt(&self, offer: &Offer, prompt: PanelPrompt) {
        assert!(self.target(prompt.scope.grant.get()).as_ref() == Some(&offer.target));
        assert_eq!(prompt.scope, offer.target.scope);
        assert_eq!(prompt.shell_generation, offer.target.generation);
        assert!(self.state.shell.request_panel_consent(
            self.bar().expect("eligible bar"),
            prompt.client.as_fd(),
            prompt.decision.as_fd(),
        ));
    }

    async fn show_prompt(&mut self, grant: u64) -> (Process, Offer, Instant) {
        let (cli, offer, prompt) = self.offer(grant).await;
        assert_eq!(probe(&mut self.server, &mut self.state), READY);
        let previous = self.modal().and_then(|modal| modal.last_frame_seq);
        let sent = Instant::now();
        self.send_prompt(&offer, prompt);
        self.until(|f| {
            f.modal().is_some_and(|panel| {
                panel.visible
                    && panel.protection.blocked()
                    && panel.last_frame_seq.is_some()
                    && panel.last_frame_seq != previous
            })
        })
        .await;
        assert!(self.state.capture_blocked());
        assert!(probe(&mut self.server, &mut self.state).is_empty());
        assert!(self.target(grant).is_none());
        (cli, offer, sent)
    }

    async fn wait_for_withdrawal(&mut self) {
        self.until(|f| f.modal().is_some_and(|modal| !modal.visible) && !f.state.capture_blocked())
            .await;
        assert_eq!(probe(&mut self.server, &mut self.state), READY);
    }

    async fn assert_no_grant(&mut self, offer: Offer) {
        let scope = offer.target.scope;
        assert!(self.resolve(offer).await.is_none());
        assert!(self.open(scope).await.is_none());
    }
}

#[tokio::test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and shell"]
async fn panel_process_protected_prompt_withdraws_on_client_or_broker_disconnect() {
    let mut fixture = Fixture::new();
    let _shell = fixture.launch(BUNDLED).await;
    let (cli, offer, _) = fixture.show_prompt(7).await;
    drop(cli);
    fixture.wait_for_withdrawal().await;
    fixture.assert_no_grant(offer).await;

    let (_cli, retry, _) = fixture.show_prompt(8).await;
    let scope = retry.target.scope;
    drop(retry);
    fixture.wait_for_withdrawal().await;
    assert!(fixture.open(scope).await.is_none());
}

#[tokio::test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and shell"]
async fn panel_process_protected_prompt_expires_without_a_decision() {
    let mut fixture = Fixture::new();
    let _shell = fixture.launch(BUNDLED).await;
    let (mut cli, offer, sent) = fixture.show_prompt(9).await;
    tokio::time::timeout_at(offer.deadline.into(), async {
        while fixture.modal().is_some_and(|modal| modal.visible) {
            assert!(fixture.state.capture_blocked());
            tokio::time::sleep(Duration::from_millis(20)).await;
            fixture.pump();
        }
        fixture.wait_for_withdrawal().await;
    })
    .await
    .expect("native prompt expiry");
    assert!(sent.elapsed() >= Duration::from_secs(PANEL_PROMPT_SECONDS));
    assert!(cli.0.try_wait().expect("CLI status").is_none());
    fixture.assert_no_grant(offer).await;
}
