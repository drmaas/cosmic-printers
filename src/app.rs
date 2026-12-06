// SPDX-License-Identifier: GPL-3.0-only

use cosmic::iced::platform_specific::shell::wayland::commands::popup::destroy_popup;
use cosmic::iced::window::Id;
use cosmic::iced::{Alignment, Length, Limits, Subscription, Task};
use cosmic::prelude::*;
use cosmic::surface::action::{self, LiveSettings};
use cosmic::widget;
use futures::SinkExt;

use crate::config::{self, Config, ShowIcon};
use crate::cups::{
    self, ApplyResult, BootstrapWarning, CupsSignal, JobListTrust, Queue, QueueError, Tools,
};
use crate::fl;
use crate::status::{
    self, ICON_RUNNING, JOB_STATE_PROCESSING, PanelStatus, StatusInput, Tooltip, WarningKind,
    icon_visible, panel_status, printer_icon, row_notice, truncate_chars,
};

pub const APP_ID: &str = "io.github.drmaas.CosmicPrinters";

const JOB_TRUST_REVALIDATE_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

pub struct AppModel {
    core: cosmic::Core,
    popup: Option<Id>,
    config: Config,
    queue: Queue,
    tools: Tools,
    pending: Option<Pending>,
    job_trust_revalidate_pending: bool,
    job_trust_probe_generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    CancelJob {
        printer: String,
        job_id: u32,
        name: String,
    },
    CancelAll {
        printer: String,
        job_ids: Vec<u32>,
    },
    FailureReport {
        lines: Vec<String>,
    },
}

#[derive(Debug, Clone)]
pub enum Message {
    TogglePopup,
    PopupClosed(Id),
    Surface(cosmic::surface::Action<Message>),
    UpdateConfig(Config),
    ShowIcon(usize),
    Snapshot(Queue),
    Cups(CupsSignal),
    Tools(Tools),
    OpenPrinterSettings(Option<String>),
    OpenProperties(String),
    AskCancelJob {
        printer: String,
        job_id: u32,
        name: String,
    },
    AskCancelAll {
        printer: String,
        job_ids: Vec<u32>,
    },
    ConfirmPending,
    DismissDialog,
    SendToFront {
        printer: String,
        job_id: u32,
    },
    PropertiesOpened,
    RevalidateJobListTrust,
    JobListTrustProbe {
        generation: u64,
        inputs: cups::JobTrustRestoreInputs,
    },
}

impl cosmic::Application for AppModel {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Message;

    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &cosmic::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    fn init(
        core: cosmic::Core,
        _flags: Self::Flags,
    ) -> (Self, Task<cosmic::Action<Self::Message>>) {
        let app = Self {
            core,
            popup: None,
            config: config::load(),
            queue: Queue::empty(),
            tools: Tools {
                config_tool: false,
                properties: false,
            },
            pending: None,
            job_trust_revalidate_pending: false,
            job_trust_probe_generation: 0,
        };
        (
            app,
            Task::batch([
                cosmic::task::future(async { Message::Snapshot(cups::bootstrap().await) }),
                cosmic::task::future(async { Message::Tools(cups::detect_tools().await) }),
            ]),
        )
    }

    fn on_close_requested(&self, id: Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn view(&self) -> Element<'_, Self::Message> {
        let status = self.panel_status();
        if !icon_visible(
            self.config.show_icon,
            self.queue.printers.len(),
            status.job_count,
            status.needs_attention(),
        ) {
            return widget::Space::new()
                .width(Length::Fixed(0.0))
                .height(Length::Fixed(0.0))
                .into();
        }

        let icon_size = self.core.applet.suggested_size(true).0;
        let (major, minor) = self.core.applet.suggested_padding(true);
        let (horizontal, vertical) = if self.core.applet.is_horizontal() {
            (major, minor)
        } else {
            (minor, major)
        };
        let icon = widget::icon::from_name(status.icon)
            .symbolic(true)
            .size(icon_size);
        let content: Element<'_, Message> = if status.job_count > 0 {
            let count = widget::text(status.job_count.to_string());
            if self.core.applet.is_horizontal() {
                widget::Row::new()
                    .push(icon)
                    .push(count)
                    .spacing(4)
                    .align_y(Alignment::Center)
                    .into()
            } else {
                widget::Column::new()
                    .push(icon)
                    .push(count)
                    .spacing(2)
                    .align_x(Alignment::Center)
                    .into()
            }
        } else {
            icon.into()
        };

        let button = widget::button::custom(content)
            .padding([vertical as f32, horizontal as f32])
            .on_press(Message::TogglePopup)
            .class(cosmic::theme::Button::AppletIcon);
        self.core
            .applet
            .applet_tooltip(
                button,
                self.tooltip_text(&status),
                self.popup.is_some(),
                Message::Surface,
                self.core.main_window_id(),
            )
            .into()
    }

    fn view_window(&self, id: Id) -> Element<'_, Self::Message> {
        if self.popup != Some(id) {
            return widget::text("").into();
        }
        // `popup_container` uses `theme.transparent` for its panel palette on each draw.
        let _ = popup_presentation(cosmic::theme::active().transparent);
        let content = if let Some(pending) = &self.pending {
            self.confirm_dialog(pending)
        } else {
            self.popup_list(id)
        };
        self.core.applet.popup_container(content).into()
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        Subscription::batch(vec![
            self.core()
                .watch_config::<Config>(Self::APP_ID)
                .map(|update| Message::UpdateConfig(update.config)),
            cups_subscription(),
        ])
    }

    fn update(&mut self, message: Self::Message) -> Task<cosmic::Action<Self::Message>> {
        match message {
            Message::TogglePopup => return self.toggle_popup(),
            Message::PopupClosed(id) => {
                if self.popup == Some(id) {
                    self.popup = None;
                    clear_pending_on_popup_closed(&mut self.pending);
                }
            }
            Message::Surface(action) => {
                return Task::done(cosmic::action::surface(action));
            }
            Message::UpdateConfig(config) => self.config = config,
            Message::ShowIcon(index) => {
                self.config.show_icon = ShowIcon::from_index(index);
                config::save(&self.config);
            }
            Message::Snapshot(queue) => {
                self.queue = queue;
                self.invalidate_job_trust_probe();
            }
            Message::Cups(signal) => {
                let schedule_revalidate =
                    job_signal(&signal) && self.queue.job_list_trust == JobListTrust::Degraded;
                if self.queue.handle_signal(signal) == ApplyResult::Reset {
                    self.invalidate_job_trust_probe();
                    return cosmic::task::future(async {
                        Message::Snapshot(cups::bootstrap().await)
                    });
                }
                if schedule_revalidate {
                    self.invalidate_job_trust_probe();
                    return self.schedule_debounced_job_trust_revalidation();
                }
            }
            Message::RevalidateJobListTrust => {
                if self.queue.job_list_trust != JobListTrust::Degraded {
                    self.job_trust_revalidate_pending = false;
                    return Task::none();
                }
                let generation = self.stamp_job_trust_probe();
                self.job_trust_revalidate_pending = false;
                return cosmic::task::future(async move {
                    let inputs = tokio::task::spawn_blocking(cups::query_job_trust_restore_inputs)
                        .await
                        .unwrap_or(cups::JobTrustRestoreInputs {
                            jobs: None,
                            printers: None,
                        });
                    Message::JobListTrustProbe { generation, inputs }
                });
            }
            Message::JobListTrustProbe { generation, inputs } => {
                return self.apply_job_list_trust_probe(generation, inputs);
            }
            Message::Tools(tools) => self.tools = tools,
            Message::OpenPrinterSettings(printer) => {
                if let Err(error) = cups::open_config_tool(printer.as_deref()) {
                    eprintln!("cosmic-printers: {error}");
                }
                return self.close_popup();
            }
            Message::OpenProperties(printer) => {
                let close = self.close_popup();
                let open = cosmic::task::future(async move {
                    if let Err(error) = cups::open_properties(&printer).await {
                        eprintln!("cosmic-printers: {error}");
                    }
                    Message::PropertiesOpened
                });
                return Task::batch([close, open]);
            }
            Message::AskCancelJob {
                printer,
                job_id,
                name,
            } => {
                self.pending = Some(Pending::CancelJob {
                    printer,
                    job_id,
                    name,
                });
            }
            Message::AskCancelAll { printer, job_ids } => {
                self.pending = Some(Pending::CancelAll { printer, job_ids });
            }
            Message::ConfirmPending => {
                if let Some(pending) = self.pending.take()
                    && let Some(outcome) = confirm(pending)
                {
                    self.pending = Some(Pending::FailureReport {
                        lines: cancel_all_report_lines(&outcome),
                    });
                }
            }
            Message::DismissDialog => self.pending = None,
            Message::SendToFront { printer, job_id } => {
                match cups::prioritize_job(&printer, job_id) {
                    Ok(()) => {
                        if let Some(item) = self.queue.printers.get_mut(&printer) {
                            cups::send_job_to_front(&mut item.jobs, job_id);
                        }
                    }
                    Err(error) => eprintln!("cosmic-printers: {error}"),
                }
            }
            Message::PropertiesOpened => {}
        }
        Task::none()
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}

impl AppModel {
    fn stamp_job_trust_probe(&mut self) -> u64 {
        self.job_trust_probe_generation += 1;
        self.job_trust_probe_generation
    }

    fn invalidate_job_trust_probe(&mut self) {
        self.job_trust_probe_generation += 1;
    }

    fn apply_job_list_trust_probe(
        &mut self,
        generation: u64,
        inputs: cups::JobTrustRestoreInputs,
    ) -> Task<cosmic::Action<Message>> {
        let degraded = self.queue.job_list_trust == JobListTrust::Degraded;
        if !job_trust_probe_apply_allowed(generation, self.job_trust_probe_generation, degraded) {
            if degraded {
                return self.schedule_debounced_job_trust_revalidation();
            }
            return Task::none();
        }
        cups::try_restore_job_list_trust(&mut self.queue, &inputs);
        Task::none()
    }

    fn panel_status(&self) -> PanelStatus {
        let inputs = self
            .queue
            .printers
            .values()
            .map(|printer| StatusInput {
                display_name: printer.display_name.clone(),
                state: printer.state,
                state_reasons: printer.state_reasons.clone(),
                accepting: printer.accepting,
                job_count: printer.jobs.len(),
            })
            .collect::<Vec<_>>();
        let jobs_degraded = self.queue.job_list_trust == JobListTrust::Degraded;
        panel_status(&inputs, jobs_degraded)
    }

    fn tooltip_text(&self, status: &PanelStatus) -> String {
        match &status.tooltip {
            Tooltip::Printers => fl!("tooltip-printers"),
            Tooltip::JobsUnavailable => fl!("jobs-unavailable"),
            Tooltip::Jobs(count) => fl!("job-count", count = count_arg(*count)),
            Tooltip::Warning { printer, kind } => {
                let message = warning_text(*kind);
                fl!(
                    "printer-warning",
                    printer = printer.as_str(),
                    message = message.as_str()
                )
            }
        }
    }

    fn toggle_popup(&mut self) -> Task<cosmic::Action<Message>> {
        if let Some(id) = self.popup.take() {
            self.pending = None;
            return destroy_popup(id);
        }
        let Some(parent) = self.core.main_window_id() else {
            return Task::none();
        };
        let open_popup = cosmic::surface::surface_task(action::app_popup(
            |_| popup_live_settings(),
            move |app: &mut Self| {
                let id = Id::unique();
                app.popup = Some(id);
                let mut settings = app
                    .core
                    .applet
                    .get_popup_settings(parent, id, None, None, None);
                settings.positioner.size_limits = Limits::NONE
                    .min_width(300.0)
                    .max_width(372.0)
                    .min_height(1.0)
                    .max_height(1080.0);
                settings
            },
            None,
        ));
        Task::batch([open_popup, self.probe_job_list_trust()])
    }

    fn probe_job_list_trust(&mut self) -> Task<cosmic::Action<Message>> {
        if self.queue.job_list_trust != JobListTrust::Degraded {
            return Task::none();
        }
        cosmic::task::future(async { Message::RevalidateJobListTrust })
    }

    fn schedule_debounced_job_trust_revalidation(&mut self) -> Task<cosmic::Action<Message>> {
        if self.queue.job_list_trust != JobListTrust::Degraded || self.job_trust_revalidate_pending
        {
            return Task::none();
        }
        self.job_trust_revalidate_pending = true;
        cosmic::task::future(async move {
            tokio::time::sleep(JOB_TRUST_REVALIDATE_DELAY).await;
            Message::RevalidateJobListTrust
        })
    }

    fn close_popup(&mut self) -> Task<cosmic::Action<Message>> {
        self.pending = None;
        match self.popup.take() {
            Some(id) => destroy_popup(id),
            None => Task::none(),
        }
    }

    fn confirm_dialog(&self, pending: &Pending) -> Element<'_, Message> {
        match pending {
            Pending::FailureReport { lines } => widget::dialog()
                .title(fl!("cancel-all-report-title"))
                .body(lines.join("\n"))
                .primary_action(
                    widget::button::standard(fl!("cancel-all-report-close"))
                        .on_press(Message::DismissDialog),
                )
                .into(),
            Pending::CancelJob { name, .. } => widget::dialog()
                .title(fl!("cancel-one-title"))
                .body(fl!("cancel-one-body", name = name.as_str()))
                .primary_action(
                    widget::button::destructive(fl!("cancel-printing"))
                        .on_press(Message::ConfirmPending),
                )
                .secondary_action(
                    widget::button::standard(fl!("keep")).on_press(Message::DismissDialog),
                )
                .into(),
            Pending::CancelAll { .. } => widget::dialog()
                .title(fl!("cancel-all-title"))
                .body(fl!("cancel-all-body"))
                .primary_action(
                    widget::button::destructive(fl!("cancel-printing"))
                        .on_press(Message::ConfirmPending),
                )
                .secondary_action(
                    widget::button::standard(fl!("keep")).on_press(Message::DismissDialog),
                )
                .into(),
        }
    }

    fn popup_list(&self, id: Id) -> Element<'_, Message> {
        let mut column = widget::Column::new()
            .spacing(12)
            .padding(16)
            .width(Length::Fill);
        if let Some(error) = self.queue.error {
            column = column.push(widget::text(queue_error_text(error)));
        } else if self.queue.job_list_trust == JobListTrust::Degraded {
            column = column.push(widget::text(bootstrap_warning_text(
                BootstrapWarning::JobsUnavailable,
            )));
        }

        if self.queue.printers.is_empty() {
            column = column.push(self.printers_button(None));
        } else {
            let mut previous_had_jobs = false;
            for printer in self.queue.printers.values() {
                if previous_had_jobs || !printer.jobs.is_empty() {
                    column = column.push(widget::divider::horizontal::default());
                }
                previous_had_jobs = !printer.jobs.is_empty();
                column = column.push(self.printer_block(printer));
            }
            column = column.push(widget::divider::horizontal::default());
            column = column.push(self.printers_button(None));
        }

        let labels = vec![fl!("show-always"), fl!("show-printers"), fl!("show-jobs")];
        let show_icon = widget::settings::item(
            fl!("show-icon"),
            widget::dropdown::popup_dropdown(
                labels,
                Some(self.config.show_icon.index()),
                Message::ShowIcon,
                id,
                Message::Surface,
                |message| message,
            ),
        );
        column = column.push(show_icon);
        column.into()
    }

    fn printers_button(&self, printer: Option<String>) -> Element<'_, Message> {
        let message = self
            .tools
            .config_tool
            .then_some(Message::OpenPrinterSettings(printer));
        widget::button::text(fl!("printers"))
            .on_press_maybe(message)
            .width(Length::Fill)
            .into()
    }

    fn printer_block(&self, printer: &cups::Printer) -> Element<'_, Message> {
        let mut block = widget::Column::new().spacing(4).width(Length::Fill);
        let mut header = widget::Row::new()
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill);
        let label = widget::Row::new()
            .spacing(8)
            .align_y(Alignment::Center)
            .push(
                widget::icon::from_name(printer_icon(printer.state, &printer.state_reasons))
                    .symbolic(true)
                    .size(16),
            )
            .push(widget::text(printer.display_name.clone()).width(Length::Fill));
        let open = self
            .tools
            .config_tool
            .then(|| Message::OpenPrinterSettings(Some(printer.name.clone())));
        header = header.push(
            widget::button::custom(label)
                .on_press_maybe(open)
                .width(Length::Fill),
        );
        if self.tools.properties {
            header = header.push(action_button(
                "emblem-system-symbolic",
                fl!("show-properties"),
                Message::OpenProperties(printer.name.clone()),
            ));
        }
        block = block.push(header);

        if let Some(kind) = row_notice(&printer.state_reasons, printer.accepting) {
            block = block.push(widget::text(warning_text(kind)).size(12));
        }

        let first_processing = printer
            .jobs
            .first()
            .is_some_and(|(_, job)| job.state == JOB_STATE_PROCESSING);
        for (index, job) in printer.jobs.values().enumerate() {
            block = block.push(self.job_row(printer, job, index, first_processing));
        }
        if printer.jobs.len() > 1 {
            let job_ids = printer.jobs.keys().copied().collect::<Vec<_>>();
            block = block.push(self.cancel_all_row(&printer.name, job_ids));
        }
        block.into()
    }

    fn job_row(
        &self,
        printer: &cups::Printer,
        job: &cups::Job,
        index: usize,
        first_processing: bool,
    ) -> Element<'_, Message> {
        let title = if job.name.is_empty() {
            fl!("unknown")
        } else {
            truncate_chars(&job.name, 30)
        };
        let mut title_row = widget::Row::new().spacing(8).align_y(Alignment::Center);
        if job.state == JOB_STATE_PROCESSING {
            title_row = title_row.push(
                widget::icon::from_name(ICON_RUNNING)
                    .symbolic(true)
                    .size(16),
            );
        }
        title_row = title_row
            .push(widget::text(title).width(Length::Fill))
            .push(widget::text(job.created_display.clone()).size(12));

        let mut actions = widget::Row::new().spacing(4);
        if status::can_send_to_front(index, first_processing) {
            actions = actions.push(action_button(
                "go-up-symbolic",
                fl!("send-to-front"),
                Message::SendToFront {
                    printer: printer.name.clone(),
                    job_id: job.id,
                },
            ));
        }
        let name = if job.name.is_empty() {
            fl!("unknown")
        } else {
            job.name.clone()
        };
        actions = actions.push(action_button(
            "edit-delete-symbolic",
            fl!("cancel-job"),
            Message::AskCancelJob {
                printer: printer.name.clone(),
                job_id: job.id,
                name,
            },
        ));

        widget::Column::new()
            .spacing(2)
            .push(title_row)
            .push(actions)
            .into()
    }

    fn cancel_all_row(&self, printer: &str, job_ids: Vec<u32>) -> Element<'_, Message> {
        widget::Row::new()
            .spacing(8)
            .align_y(Alignment::Center)
            .push(widget::text(fl!("cancel-all")).width(Length::Fill))
            .push(action_button(
                "edit-delete-symbolic",
                fl!("cancel-all"),
                Message::AskCancelAll {
                    printer: printer.to_string(),
                    job_ids,
                },
            ))
            .into()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct CancelAllOutcome {
    total: usize,
    succeeded: usize,
    failures: Vec<(u32, String)>,
}

fn cancel_all_jobs<F>(printer: &str, job_ids: &[u32], mut cancel: F) -> CancelAllOutcome
where
    F: FnMut(&str, u32) -> Result<(), String>,
{
    let total = job_ids.len();
    let mut succeeded = 0usize;
    let mut failures = Vec::new();
    for &job_id in job_ids {
        match cancel(printer, job_id) {
            Ok(()) => succeeded += 1,
            Err(error) => failures.push((job_id, error)),
        }
    }
    CancelAllOutcome {
        total,
        succeeded,
        failures,
    }
}

fn cancel_all_report_lines(outcome: &CancelAllOutcome) -> Vec<String> {
    if outcome.failures.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![fl!(
        "cancel-all-partial-summary",
        succeeded = count_arg(outcome.succeeded),
        total = count_arg(outcome.total),
    )];
    for (job_id, error) in &outcome.failures {
        lines.push(fl!(
            "cancel-all-job-error",
            job_id = i64::from(*job_id),
            error = error.as_str(),
        ));
    }
    lines
}

fn report_cancel_all(outcome: &CancelAllOutcome) {
    for line in cancel_all_report_lines(outcome) {
        eprintln!("cosmic-printers: {line}");
    }
}

fn clear_pending_on_popup_closed(pending: &mut Option<Pending>) {
    if matches!(pending.as_ref(), Some(Pending::FailureReport { .. })) {
        return;
    }
    *pending = None;
}

fn confirm(pending: Pending) -> Option<CancelAllOutcome> {
    match pending {
        Pending::CancelJob {
            printer, job_id, ..
        } => {
            if let Err(error) = cups::cancel_job(&printer, job_id) {
                eprintln!("cosmic-printers: {error}");
            }
            None
        }
        Pending::CancelAll { printer, job_ids } => {
            let outcome = cancel_all_jobs(&printer, &job_ids, cups::cancel_job);
            if outcome.failures.is_empty() {
                None
            } else {
                report_cancel_all(&outcome);
                Some(outcome)
            }
        }
        Pending::FailureReport { .. } => None,
    }
}

/// Background and blur behavior for the applet popup, aligned with stock COSMIC applets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PopupPresentation {
    /// When true, use the theme's transparent (frosted) background palette.
    transparent_palette: bool,
}

/// Live Wayland surface overrides for the popup. Leaves blur unset so libcosmic enables
/// compositor blur when COSMIC applet transparency is on (same as network/audio applets).
fn popup_live_settings() -> LiveSettings {
    LiveSettings::default()
}

/// Maps libcosmic's live `Theme::transparent` flag to the palette `popup_container` uses.
fn popup_presentation(theme_transparent: bool) -> PopupPresentation {
    PopupPresentation {
        transparent_palette: theme_transparent,
    }
}

fn action_button<'a>(
    icon_name: &'a str,
    tooltip: impl Into<std::borrow::Cow<'a, str>>,
    message: Message,
) -> Element<'a, Message> {
    widget::button::icon(widget::icon::from_name(icon_name).symbolic(true).size(16))
        .tooltip(tooltip)
        .on_press(message)
        .into()
}

fn warning_text(kind: WarningKind) -> String {
    match kind {
        WarningKind::OutOfPaper => fl!("out-of-paper"),
        WarningKind::PaperJam => fl!("paper-jam"),
        WarningKind::LowOnPaper => fl!("low-on-paper"),
        WarningKind::OutOfToner => fl!("out-of-toner"),
        WarningKind::LowToner => fl!("low-toner"),
        WarningKind::CartridgeMissing => fl!("cartridge-missing"),
        WarningKind::CoverOpen => fl!("cover-open"),
        WarningKind::Offline => fl!("offline"),
        WarningKind::Connecting => fl!("connecting"),
        WarningKind::MissingFilter => fl!("missing-filter"),
        WarningKind::Paused => fl!("paused"),
        WarningKind::PrinterError => fl!("printer-error"),
        WarningKind::Stopped => fl!("stopped"),
        WarningKind::NotAccepting => fl!("not-accepting"),
    }
}

fn queue_error_text(error: QueueError) -> String {
    match error {
        QueueError::NoClient => fl!("no-cups-client"),
        QueueError::ListFailed => fl!("list-failed"),
    }
}

fn bootstrap_warning_text(warning: BootstrapWarning) -> String {
    match warning {
        BootstrapWarning::JobsUnavailable => fl!("jobs-unavailable"),
    }
}

fn count_arg(count: usize) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

fn job_signal(signal: &CupsSignal) -> bool {
    matches!(
        signal,
        CupsSignal::JobUpsert { .. } | CupsSignal::JobRemoved { .. }
    )
}

#[must_use]
fn job_trust_probe_apply_allowed(
    stamped_generation: u64,
    current_generation: u64,
    degraded: bool,
) -> bool {
    stamped_generation == current_generation && degraded
}

fn cups_subscription() -> Subscription<Message> {
    Subscription::run(cups_stream)
}

fn cups_stream() -> impl futures::stream::Stream<Item = Message> + Send + 'static {
    cosmic::iced::stream::channel(64, async |mut output| {
        loop {
            let mut notifier = match cups::Notifier::connect().await {
                Ok(notifier) => notifier,
                Err(error) => {
                    eprintln!("cosmic-printers: {error}");
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    continue;
                }
            };
            while let Some(signal) = notifier.recv().await {
                if output.send(Message::Cups(signal)).await.is_err() {
                    return;
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Once;

    use crate::fl;
    use crate::i18n;

    use super::{
        CancelAllOutcome, Pending, PopupPresentation, cancel_all_jobs, cancel_all_report_lines,
        clear_pending_on_popup_closed, job_trust_probe_apply_allowed, popup_live_settings,
        popup_presentation,
    };

    static INIT_I18N: Once = Once::new();

    fn init_i18n() {
        INIT_I18N.call_once(|| i18n::init(&[]));
    }

    #[test]
    fn popup_presentation_follows_theme_transparency() {
        assert_eq!(
            popup_presentation(true),
            PopupPresentation {
                transparent_palette: true,
            }
        );
        assert_eq!(
            popup_presentation(false),
            PopupPresentation {
                transparent_palette: false,
            }
        );
        assert_eq!(popup_live_settings().blur, None);
    }

    #[test]
    fn stale_job_trust_probe_generation_is_discarded() {
        assert!(!job_trust_probe_apply_allowed(1, 2, true));
        assert!(job_trust_probe_apply_allowed(2, 2, true));
        assert!(!job_trust_probe_apply_allowed(2, 2, false));
    }

    #[test]
    fn cancel_all_collects_every_failure() {
        let outcome = cancel_all_jobs("office", &[1, 2, 3], |_printer, job_id| match job_id {
            1 | 3 => Err(format!("failed to cancel job {job_id}")),
            _ => Ok(()),
        });
        assert_eq!(
            outcome,
            CancelAllOutcome {
                total: 3,
                succeeded: 1,
                failures: vec![
                    (1, "failed to cancel job 1".to_string()),
                    (3, "failed to cancel job 3".to_string()),
                ],
            }
        );
    }

    #[test]
    fn popup_closed_drops_confirm_pending() {
        let mut pending = Some(Pending::CancelAll {
            printer: "office".into(),
            job_ids: vec![1, 2],
        });
        clear_pending_on_popup_closed(&mut pending);
        assert!(pending.is_none());
    }

    #[test]
    fn popup_closed_keeps_failure_report() {
        let mut pending = Some(Pending::FailureReport {
            lines: vec!["Canceled 1 of 3 jobs".into()],
        });
        clear_pending_on_popup_closed(&mut pending);
        assert!(matches!(pending, Some(Pending::FailureReport { .. })));
    }

    #[test]
    fn partial_cancel_report_survives_external_popup_close() {
        init_i18n();
        let outcome = cancel_all_jobs("office", &[1, 2, 3], |_printer, job_id| match job_id {
            1 | 3 => Err(format!("failed to cancel job {job_id}")),
            _ => Ok(()),
        });
        let lines = cancel_all_report_lines(&outcome);
        let mut pending = Some(Pending::FailureReport {
            lines: lines.clone(),
        });
        clear_pending_on_popup_closed(&mut pending);
        assert_eq!(pending, Some(Pending::FailureReport { lines }),);
    }

    #[test]
    fn cancel_all_reports_summary_and_each_error() {
        init_i18n();
        let outcome = cancel_all_jobs("office", &[1, 2, 3], |_printer, job_id| match job_id {
            1 | 3 => Err(format!("failed to cancel job {job_id}")),
            _ => Ok(()),
        });
        assert_eq!(
            cancel_all_report_lines(&outcome),
            vec![
                fl!(
                    "cancel-all-partial-summary",
                    succeeded = 1_i64,
                    total = 3_i64,
                ),
                fl!(
                    "cancel-all-job-error",
                    job_id = 1_i64,
                    error = "failed to cancel job 1",
                ),
                fl!(
                    "cancel-all-job-error",
                    job_id = 3_i64,
                    error = "failed to cancel job 3",
                ),
            ]
        );
    }
}
