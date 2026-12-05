//! Worker block exchange transport, stop/cancel retirement, and sidechain/discrete-aux wrappers.
use super::*;

impl Prepared {
    pub(super) fn exchange_armed_with_mode(
        &mut self,
        block: Block,
        options: ExchangeOptions<'_>,
    ) -> Result<protocol::EditorPcm> {
        let metadata = self
            .authored_parameter_metadata
            .take()
            .ok_or(Error::Protocol(
                "authored parameter capability is not armed",
            ))?;
        let result = self.exchange_authored_with_manual_on_worker(block, &metadata, options);
        self.authored_parameter_metadata = Some(metadata);
        result
    }

    pub(super) fn exchange_on_worker_with_metadata(
        &mut self,
        block: Block,
        options: ExchangeOptions<'_>,
    ) -> Result<protocol::EditorPcm> {
        if self.faulted || self.retired.is_some() {
            return Err(Error::Protocol("instance lease is retired or faulted"));
        }
        let result = self.exchange(block, options);
        if result.is_err() {
            self.faulted = true;
            self.lease.cancel_native();
        }
        result
    }
    fn exchange(
        &mut self,
        block: Block,
        options: ExchangeOptions<'_>,
    ) -> Result<protocol::EditorPcm> {
        let ExchangeOptions {
            metadata,
            manual_parameter,
            observe_editor,
            editor_touch,
            dense,
            extras:
                ExchangeExtras {
                    sidechain,
                    discrete_aux,
                },
        } = options;
        let expected_discrete_aux = match (self.discrete_aux_outputs, discrete_aux) {
            (None, None) => None,
            (Some(expected), Some(dst)) => Some((expected, dst)),
            (Some(_), None) => {
                return Err(Error::Protocol(
                    "discrete auxiliary output instance requires a discrete output buffer",
                ));
            }
            (None, Some(_)) => {
                return Err(Error::Protocol(
                    "discrete auxiliary outputs were not enabled during preparation",
                ));
            }
        };
        self.check_live_capture_deadline()?;
        self.check_parameter_page_deadline()?;
        self.config.validate_block_fast(&block, self.sequence)?;
        if let Some(aux) = sidechain
            && (aux.len() != usize::from(block.frames)
                || !aux.iter().flatten().all(|sample| sample.is_finite()))
        {
            return Err(Error::Protocol("sidechain key samples refused"));
        }
        let next = self
            .sequence
            .checked_add(1)
            .ok_or(Error::Protocol("instance sequence exhausted"))?;
        let bytes = self.packet.request_buffer()?;
        let mut length = match (metadata, dense) {
            (Some(metadata), Some(dense)) => {
                crate::transport::wire::encode_validated_dense_authored_into_slice(
                    bytes,
                    &block,
                    dense,
                    manual_parameter,
                    &|id| metadata.step_count(id),
                )
            }
            (Some(metadata), None) => crate::transport::wire::encode_validated_authored_into_slice(
                bytes,
                &block,
                manual_parameter,
                &|id| metadata.step_count(id),
            ),
            (None, None) => crate::transport::wire::encode_validated_into_slice(bytes, &block),
            (None, Some(_)) => return Err(Error::Protocol("dense parameter metadata is missing")),
        }
        .map_err(Error::Io)?;
        if let Some(aux) = sidechain {
            let sidechain_bytes = aux.len() * 8;
            let end = length + sidechain_bytes;
            let dst = bytes
                .get_mut(length..end)
                .ok_or(Error::Protocol("sidechain packet extent exceeds its bound"))?;
            let mut at = 0;
            for frame in aux {
                dst[at..at + 4].copy_from_slice(&frame[0].to_le_bytes());
                dst[at + 4..at + 8].copy_from_slice(&frame[1].to_le_bytes());
                at += 8;
            }
            length = end;
            bytes[5] |= (protocol::SIDECHAIN_PCM_BIT >> 8) as u8;
        }
        if let Some(plan) = editor_touch {
            let mut append = |plan: &[u8], bit: u16| -> Result<()> {
                let end = length + plan.len();
                bytes
                    .get_mut(length..end)
                    .ok_or(Error::Protocol(
                        "editor touch packet extent exceeds its bound",
                    ))?
                    .copy_from_slice(plan);
                length = end;
                bytes[5] |= (bit >> 8) as u8;
                Ok(())
            };
            match plan {
                EditorTouchMode::Single(plan) => append(&plan.wire()?, protocol::EDITOR_TOUCH_BIT)?,
                EditorTouchMode::Group(plan) => {
                    append(&plan.wire(), protocol::EDITOR_GROUP_TOUCH_BIT)?
                }
            }
        }
        if expected_discrete_aux.is_some() {
            bytes[4] |= protocol::DISCRETE_AUX_OUTPUTS_BIT as u8;
        }
        if observe_editor {
            bytes[5] |= (protocol::EDITOR_PCM_BIT >> 8) as u8;
        }
        bytes[5] |= ((protocol::SDK_TIMING_BIT | protocol::SDK_THREAD_CPU_BIT) >> 8) as u8;
        let until = end_after(self.limits.exchange)?;
        let token = self.lease.cancellation.clone();
        self.lease.channel.send_pcm(
            &bytes[..length],
            self.lease.shm.as_deref_mut(),
            until,
            &mut || token.check(),
        )?;
        self.lease.channel.read_with_shm(
            &mut self.packet,
            self.lease.shm.as_deref_mut(),
            until,
            &mut || token.check(),
        )?;
        if self.packet.magic() == b"HXVIER01" {
            return Err(Error::Worker(protocol::error(
                self.packet.body()?,
                self.config.binding,
            )?));
        }
        let output = if let Some(EditorTouchMode::Single(plan)) = editor_touch {
            protocol::editor_touch_pcm_with_discrete_aux(
                self.packet.data(),
                &self.config,
                self.sequence,
                self.last_pcm_edit_sequence,
                plan,
                self.last_pcm_restoration_sequence,
                expected_discrete_aux,
            )?
        } else if let Some(EditorTouchMode::Group(plan)) = editor_touch {
            protocol::editor_group_touch_pcm_with_discrete_aux(
                self.packet.data(),
                &self.config,
                self.sequence,
                self.last_pcm_edit_sequence,
                plan,
                self.last_pcm_restoration_sequence,
                expected_discrete_aux,
            )?
        } else if observe_editor {
            protocol::editor_pcm_with_discrete_aux(
                self.packet.data(),
                &self.config,
                self.sequence,
                self.last_pcm_edit_sequence,
                expected_discrete_aux,
            )?
        } else {
            protocol::timed_pcm_with_discrete_aux(
                self.packet.data(),
                &self.config,
                self.sequence,
                expected_discrete_aux,
            )?
        };
        if output.sdk_process_ns.is_none() {
            return Err(Error::Protocol("missing requested SDK processing timing"));
        }
        token.check()?;
        if let Some(last) = output.performs.as_slice().last() {
            self.last_pcm_edit_sequence = last.sequence;
        }
        if let Some(restored) = output.restorations.as_slice().last() {
            self.last_pcm_restoration_sequence = restored.sequence;
        }
        self.sequence = next;
        Ok(output)
    }
    pub fn stop_and_reap_on_control(&mut self) -> Result<Retirement> {
        if self.parameter_page.is_some() || self.has_pending_control_controller_on_control() {
            return Err(Error::Protocol("controller page is still pending"));
        }
        if self.live_capture.is_some() || self.has_pending_control_capture_on_control() {
            return Err(Error::Protocol("native capture is still pending"));
        }
        if self.faulted {
            return Err(Error::Protocol("faulted instance requires cancellation"));
        }
        if let Some(value) = self.retired {
            return Ok(value);
        }
        let frames = self
            .sequence
            .checked_mul(u64::from(self.config.quantum))
            .ok_or(Error::Protocol("instance position exhausted"))?;
        let until = end_after(self.limits.retirement)?;
        let token = self.lease.cancellation.clone();
        let work = (|| {
            self.lease.channel.send(
                &protocol::stop(self.config.binding, self.sequence, frames),
                until,
                &mut || token.check(),
            )?;
            self.lease
                .channel
                .read(&mut self.packet, until, &mut || token.check())?;
            if self.packet.magic() != b"HXVITR01" {
                return Err(Error::Protocol("missing instance retirement terminal"));
            }
            let terminal = Terminal::decode(self.packet.body()?, self.config.binding)?;
            if let Some(shm) = &self.lease.shm {
                shm.set_fault();
            }
            let status = wait(&mut self.lease.child, until, &mut || token.check())?;
            let retired = Retirement {
                status,
                terminal: Some(terminal),
            };
            self.retired = Some(retired);
            token.check()?;
            self.lease.channel.reject_queued_after_reap()?;
            // A clean process-only stop can leave the module mapped until
            // the OS reclaims it. Require the same terminal and reaped status.
            if terminal.failure != 0
                || !terminal.closed
                || terminal.blocks != self.sequence
                || terminal.frames != frames
                || !status.success()
            {
                return Err(Error::Protocol(
                    "instance retirement was not clean normal completion",
                ));
            }
            Ok(retired)
        })();
        if work.is_err() {
            self.faulted = true;
            self.lease.cancel_native();
        }
        work
    }
    pub fn cancel_and_reap_on_control(&mut self) -> Result<Retirement> {
        if let Some(value) = self.retired {
            return Ok(value);
        }
        self.faulted = true;
        self.lease.cancel_native();
        let until = end_after(self.limits.retirement)?;
        let status = wait(&mut self.lease.child, until, &mut || Ok(()))?;
        let retired = Retirement {
            status,
            terminal: None,
        };
        self.retired = Some(retired);
        Ok(retired)
    }
}
/// Scoped worker-lane exchange handle carrying an optional aligned stereo
/// sidechain key slice for one PCM exchange.
pub struct SidechainExchange<'a> {
    pub(super) instance: &'a mut Prepared,
    pub(super) sidechain: Option<&'a [[f32; 2]]>,
}
impl<'a> SidechainExchange<'a> {
    fn extras(sidechain: Option<&'a [[f32; 2]]>) -> ExchangeExtras<'a> {
        ExchangeExtras {
            sidechain,
            discrete_aux: None,
        }
    }
    pub fn exchange_timed_on_worker(self, block: Block) -> Result<protocol::EditorPcm> {
        self.instance.exchange_on_worker_with_metadata(
            block,
            ExchangeOptions {
                extras: Self::extras(self.sidechain),
                ..ExchangeOptions::default()
            },
        )
    }
    pub fn exchange_editor_on_worker(self, block: Block) -> Result<protocol::EditorPcm> {
        self.instance.exchange_on_worker_with_metadata(
            block,
            ExchangeOptions {
                observe_editor: true,
                extras: Self::extras(self.sidechain),
                ..ExchangeOptions::default()
            },
        )
    }
    pub fn exchange_editor_touch_on_worker(
        self,
        block: Block,
        plan: protocol::EditorTouchPlan,
    ) -> Result<protocol::EditorPcm> {
        self.instance
            .exchange_editor_touch_with_extras(block, plan, Self::extras(self.sidechain))
    }
    pub fn exchange_armed_dense_on_worker(
        self,
        block: Block,
        dense: crate::transport::DenseParameterLane<'_>,
        manual_parameter: Option<crate::transport::ParameterPoint>,
        observe_editor: bool,
    ) -> Result<protocol::EditorPcm> {
        self.instance.exchange_armed_dense_with_extras(
            block,
            dense,
            manual_parameter,
            observe_editor,
            Self::extras(self.sidechain),
        )
    }
    pub fn exchange_armed_authored_with_editor_on_worker(
        self,
        block: Block,
        manual_parameter: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.instance.exchange_armed_with_mode(
            block,
            ExchangeOptions {
                manual_parameter,
                observe_editor: true,
                extras: Self::extras(self.sidechain),
                ..ExchangeOptions::default()
            },
        )
    }
    pub fn exchange_armed_authored_timed_on_worker(
        self,
        block: Block,
        manual: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.instance.exchange_armed_with_mode(
            block,
            ExchangeOptions {
                manual_parameter: manual,
                extras: Self::extras(self.sidechain),
                ..ExchangeOptions::default()
            },
        )
    }
    pub fn exchange_armed_authored_with_editor_touch_on_worker(
        self,
        block: Block,
        plan: protocol::EditorTouchPlan,
        manual: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.instance
            .exchange_armed_authored_with_editor_touch_and_extras(
                block,
                plan,
                manual,
                Self::extras(self.sidechain),
            )
    }
    pub fn exchange_armed_authored_with_editor_group_touch_on_worker(
        self,
        block: Block,
        plan: &protocol::EditorTouchPlanSet,
        manual: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.instance
            .exchange_armed_authored_with_editor_group_touch_and_extras(
                block,
                plan,
                manual,
                Self::extras(self.sidechain),
            )
    }
}

/// Scoped worker-lane exchange handle carrying a preallocated discrete
/// auxiliary stereo output buffer for one zero-allocation PCM exchange.
pub struct DiscreteAuxExchange<'a> {
    pub(super) instance: &'a mut Prepared,
    pub(super) aux_outputs: &'a mut protocol::DiscreteAuxOutputBlock,
}
impl<'a> DiscreteAuxExchange<'a> {
    fn extras(aux_outputs: &'a mut protocol::DiscreteAuxOutputBlock) -> ExchangeExtras<'a> {
        ExchangeExtras {
            sidechain: None,
            discrete_aux: Some(aux_outputs),
        }
    }
    pub fn exchange_on_worker(self, block: Block) -> Result<Block> {
        self.instance
            .exchange_discrete_on_worker(block, self.aux_outputs)
    }
    pub fn exchange_timed_on_worker(self, block: Block) -> Result<protocol::EditorPcm> {
        self.instance.exchange_on_worker_with_metadata(
            block,
            ExchangeOptions {
                extras: Self::extras(self.aux_outputs),
                ..ExchangeOptions::default()
            },
        )
    }
    pub fn exchange_editor_on_worker(self, block: Block) -> Result<protocol::EditorPcm> {
        self.instance.exchange_on_worker_with_metadata(
            block,
            ExchangeOptions {
                observe_editor: true,
                extras: Self::extras(self.aux_outputs),
                ..ExchangeOptions::default()
            },
        )
    }
    pub fn exchange_editor_touch_on_worker(
        self,
        block: Block,
        plan: protocol::EditorTouchPlan,
    ) -> Result<protocol::EditorPcm> {
        self.instance
            .exchange_editor_touch_with_extras(block, plan, Self::extras(self.aux_outputs))
    }
    pub fn exchange_armed_dense_on_worker(
        self,
        block: Block,
        dense: crate::transport::DenseParameterLane<'_>,
        manual_parameter: Option<crate::transport::ParameterPoint>,
        observe_editor: bool,
    ) -> Result<protocol::EditorPcm> {
        self.instance.exchange_armed_dense_with_extras(
            block,
            dense,
            manual_parameter,
            observe_editor,
            Self::extras(self.aux_outputs),
        )
    }
    pub fn exchange_armed_authored_with_editor_on_worker(
        self,
        block: Block,
        manual_parameter: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.instance.exchange_armed_with_mode(
            block,
            ExchangeOptions {
                manual_parameter,
                observe_editor: true,
                extras: Self::extras(self.aux_outputs),
                ..ExchangeOptions::default()
            },
        )
    }
    pub fn exchange_armed_authored_timed_on_worker(
        self,
        block: Block,
        manual: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.instance.exchange_armed_with_mode(
            block,
            ExchangeOptions {
                manual_parameter: manual,
                extras: Self::extras(self.aux_outputs),
                ..ExchangeOptions::default()
            },
        )
    }
    pub fn exchange_armed_authored_with_editor_touch_on_worker(
        self,
        block: Block,
        plan: protocol::EditorTouchPlan,
        manual: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.instance
            .exchange_armed_authored_with_editor_touch_and_extras(
                block,
                plan,
                manual,
                Self::extras(self.aux_outputs),
            )
    }
    pub fn exchange_armed_authored_with_editor_group_touch_on_worker(
        self,
        block: Block,
        plan: &protocol::EditorTouchPlanSet,
        manual: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.instance
            .exchange_armed_authored_with_editor_group_touch_and_extras(
                block,
                plan,
                manual,
                Self::extras(self.aux_outputs),
            )
    }
}
