use gh_workflow::{
    Event, Expression, Job, Level, Permissions, Push, Run, Step, Use, Workflow, ctx::Context,
};
use indoc::formatdoc;

use crate::tasks::workflows::{
    production_environment,
    run_bundling::{build_static_bwrap, bundle_linux, bundle_mac, bundle_windows, upload_artifact},
    run_tests,
    runners::{self, Arch, Platform},
    steps::{
        self, CommonPermissionSets, DownloadArtifactStep, FluentBuilder, NamedJob,
        TokenPermissions, dependant_job, named, release_job,
    },
    vars::{self, JobOutput, StepOutput, assets},
};

const CURRENT_ACTION_RUN_URL: &str =
    "${{ github.server_url }}/${{ github.repository }}/actions/runs/${{ github.run_id }}";
const RELEASE_ENABLED_GUARD: &str = "github.repository == 'orion-agents/orion-studio' && vars.ORION_STUDIO_RELEASE_ENABLED == 'true'";
const PRODUCTION_SIDE_EFFECT_JOBS: &[&str] = &[
    "create_draft_release",
    "compliance_check",
    "bundle_linux_aarch64",
    "bundle_linux_x86_64",
    "build_static_bwrap_linux_aarch64",
    "build_static_bwrap_linux_x86_64",
    "bundle_mac_aarch64",
    "bundle_mac_x86_64",
    "bundle_windows_aarch64",
    "bundle_windows_x86_64",
    "upload_release_assets",
    "release_compliance_check",
    "auto_release_preview",
    "push_release_update_notification",
];

pub(super) fn add_production_environments(workflow: &mut serde_yaml::Value) -> anyhow::Result<()> {
    production_environment::add_to_jobs(workflow, PRODUCTION_SIDE_EFFECT_JOBS)
}

pub(crate) fn release() -> Workflow {
    let validate_release_ref = validate_release_ref();
    let macos_tests = with_dependency(
        run_tests::run_platform_tests_no_filter(Platform::Mac),
        &validate_release_ref,
    );
    let linux_tests = with_dependency(
        run_tests::run_platform_tests_no_filter(Platform::Linux),
        &validate_release_ref,
    );
    let windows_tests = with_dependency(
        run_tests::run_platform_tests_no_filter(Platform::Windows),
        &validate_release_ref,
    );
    let macos_clippy = with_dependency(
        run_tests::clippy(Platform::Mac, None, false),
        &validate_release_ref,
    );
    let linux_clippy = with_dependency(
        run_tests::clippy(Platform::Linux, None, false),
        &validate_release_ref,
    );
    let windows_clippy = with_dependency(
        run_tests::clippy(Platform::Windows, None, false),
        &validate_release_ref,
    );
    let check_scripts = with_dependency(run_tests::check_scripts(false), &validate_release_ref);

    let create_draft_release = create_draft_release(&[&validate_release_ref]);
    let (non_blocking_compliance_run, job_output) = compliance_check(&[&validate_release_ref]);

    let bundle = ReleaseBundleJobs {
        linux_aarch64: bundle_linux(
            Arch::AARCH64,
            None,
            true,
            &[
                &validate_release_ref,
                &linux_tests,
                &linux_clippy,
                &check_scripts,
            ],
        ),
        linux_x86_64: bundle_linux(
            Arch::X86_64,
            None,
            true,
            &[
                &validate_release_ref,
                &linux_tests,
                &linux_clippy,
                &check_scripts,
            ],
        ),
        bwrap_linux_aarch64: build_static_bwrap(
            Arch::AARCH64,
            true,
            &[
                &validate_release_ref,
                &linux_tests,
                &linux_clippy,
                &check_scripts,
            ],
        ),
        bwrap_linux_x86_64: build_static_bwrap(
            Arch::X86_64,
            true,
            &[
                &validate_release_ref,
                &linux_tests,
                &linux_clippy,
                &check_scripts,
            ],
        ),
        mac_aarch64: bundle_mac(
            Arch::AARCH64,
            None,
            true,
            &[
                &validate_release_ref,
                &macos_tests,
                &macos_clippy,
                &check_scripts,
            ],
        ),
        mac_x86_64: bundle_mac(
            Arch::X86_64,
            None,
            true,
            &[
                &validate_release_ref,
                &macos_tests,
                &macos_clippy,
                &check_scripts,
            ],
        ),
        windows_aarch64: bundle_windows(
            Arch::AARCH64,
            None,
            true,
            &[
                &validate_release_ref,
                &windows_tests,
                &windows_clippy,
                &check_scripts,
            ],
        ),
        windows_x86_64: bundle_windows(
            Arch::X86_64,
            None,
            true,
            &[
                &validate_release_ref,
                &windows_tests,
                &windows_clippy,
                &check_scripts,
            ],
        ),
    };

    let upload_release_assets = upload_release_assets(&[&create_draft_release], &bundle);
    let validate_release_assets = validate_release_assets(&[&upload_release_assets]);
    let release_compliance = release_compliance_check(
        &[&upload_release_assets, &non_blocking_compliance_run],
        job_output,
    );

    let (auto_release_preview, auto_release_published) =
        auto_release_preview(&[&validate_release_assets, &release_compliance]);

    let test_jobs = [
        &macos_tests,
        &linux_tests,
        &windows_tests,
        &macos_clippy,
        &linux_clippy,
        &windows_clippy,
        &check_scripts,
    ];
    let push_slack_notification = push_release_update_notification(
        &create_draft_release,
        &upload_release_assets,
        &validate_release_assets,
        &release_compliance,
        &auto_release_preview,
        &auto_release_published,
        &test_jobs,
        &bundle,
    );

    named::workflow()
        .on(Event::default()
            .push(Push::default().tags(vec!["v*".to_string(), "!v*-pre".to_string()])))
        .concurrency(vars::one_workflow_per_non_main_branch())
        .with_minimal_permissions()
        .add_env(("CARGO_TERM_COLOR", "always"))
        .add_env(("RUST_BACKTRACE", "1"))
        .add_job(validate_release_ref.name, validate_release_ref.job)
        .add_job(macos_tests.name, macos_tests.job)
        .add_job(linux_tests.name, linux_tests.job)
        .add_job(windows_tests.name, windows_tests.job)
        .add_job(macos_clippy.name, macos_clippy.job)
        .add_job(linux_clippy.name, linux_clippy.job)
        .add_job(windows_clippy.name, windows_clippy.job)
        .add_job(check_scripts.name, check_scripts.job)
        .add_job(create_draft_release.name, create_draft_release.job)
        .add_job(
            non_blocking_compliance_run.name,
            non_blocking_compliance_run.job,
        )
        .map(|mut workflow| {
            for job in bundle.into_jobs() {
                workflow = workflow.add_job(job.name, job.job);
            }
            workflow
        })
        .add_job(upload_release_assets.name, upload_release_assets.job)
        .add_job(validate_release_assets.name, validate_release_assets.job)
        .add_job(release_compliance.name, release_compliance.job)
        .add_job(auto_release_preview.name, auto_release_preview.job)
        .add_job(push_slack_notification.name, push_slack_notification.job)
}

fn with_dependency(mut job: NamedJob, dependency: &NamedJob) -> NamedJob {
    job.job = job.job.needs([dependency.name.clone()]);
    job
}

fn validate_release_ref() -> NamedJob {
    let validate = named::bash(indoc::indoc! {r#"
        set -euo pipefail

        if [[ "${GITHUB_REF:-}" != refs/tags/* ]]; then
            echo "::error::release workflow requires a tag ref"
            exit 1
        fi
        if [[ ! "${GITHUB_REF_NAME:-}" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-pre)?$ ]]; then
            echo "::error::release tag must be vMAJOR.MINOR.PATCH or vMAJOR.MINOR.PATCH-pre"
            exit 1
        fi
        if [[ ! "${GITHUB_SHA:-}" =~ ^[0-9a-f]{40}$ ]]; then
            echo "::error::GITHUB_SHA is not an immutable commit SHA"
            exit 1
        fi

        git fetch --no-tags origin +refs/heads/main:refs/remotes/origin/main
        checked_out_sha=$(git rev-parse 'HEAD^{commit}')
        tag_sha=$(git rev-parse "${GITHUB_REF}^{commit}")
        main_sha=$(git rev-parse 'refs/remotes/origin/main^{commit}')
        if [[ "$checked_out_sha" != "$GITHUB_SHA" || "$tag_sha" != "$GITHUB_SHA" ]]; then
            echo "::error::checked-out source does not match the triggering tag commit"
            exit 1
        fi
        if ! git merge-base --is-ancestor "$GITHUB_SHA" "$main_sha"; then
            echo "::error::release tag commit is not reachable from protected main"
            exit 1
        fi
    "#});

    named::job(
        release_job(&[])
            .cond(Expression::new(RELEASE_ENABLED_GUARD))
            .runs_on(runners::LINUX_SMALL)
            .timeout_minutes(5u32)
            .add_step(
                steps::checkout_repo()
                    .with_full_history()
                    .with_fetch_tags()
                    .with_ref(Context::github().ref_())
                    .without_persisted_credentials(),
            )
            .add_step(validate),
    )
}

pub(crate) struct ReleaseBundleJobs {
    pub linux_aarch64: NamedJob,
    pub linux_x86_64: NamedJob,
    pub bwrap_linux_aarch64: NamedJob,
    pub bwrap_linux_x86_64: NamedJob,
    pub mac_aarch64: NamedJob,
    pub mac_x86_64: NamedJob,
    pub windows_aarch64: NamedJob,
    pub windows_x86_64: NamedJob,
}

impl ReleaseBundleJobs {
    pub fn jobs(&self) -> Vec<&NamedJob> {
        vec![
            &self.linux_aarch64,
            &self.linux_x86_64,
            &self.bwrap_linux_aarch64,
            &self.bwrap_linux_x86_64,
            &self.mac_aarch64,
            &self.mac_x86_64,
            &self.windows_aarch64,
            &self.windows_x86_64,
        ]
    }

    pub fn into_jobs(self) -> Vec<NamedJob> {
        vec![
            self.linux_aarch64,
            self.linux_x86_64,
            self.bwrap_linux_aarch64,
            self.bwrap_linux_x86_64,
            self.mac_aarch64,
            self.mac_x86_64,
            self.windows_aarch64,
            self.windows_x86_64,
        ]
    }
}

pub(crate) fn create_sentry_release() -> Step<Use> {
    named::uses(
        "getsentry",
        "action-release",
        "526942b68292201ac6bbb99b9a0747d4abee354c", // v3
    )
    .add_env(("SENTRY_ORG", vars::ORION_STUDIO_SENTRY_ORGANIZATION))
    .add_env(("SENTRY_PROJECT", vars::ORION_STUDIO_SENTRY_PROJECT))
    .add_env(("SENTRY_AUTH_TOKEN", vars::SENTRY_AUTH_TOKEN))
    .add_with(("environment", "production"))
}

pub(crate) fn publish_snap(
    arch: Arch,
    deps: &[&NamedJob],
    fetch_tarball: impl FnOnce(Job) -> Job,
) -> NamedJob {
    fn setup_snapcraft() -> Step<Use> {
        // Temporary: Use latest/edge until the next stable snapcraft release
        // ships a fix for snapcraft#6410
        named::uses(
            "canonical",
            "craft-actions/snapcraft/setup",
            "d2add174925f9bca7b0a826010c8e1ce2a4bbc3d", // v1.0.0
        )
        .add_with(("channel", "latest/edge"))
    }

    NamedJob {
        name: format!("publish_snap_{arch}"),
        job: fetch_tarball(release_job(deps).runs_on(arch.linux_snap_builder()))
            .add_step(setup_snapcraft())
            .add_step(steps::script("./script/snap-build --publish").add_env((
                "SNAPCRAFT_STORE_CREDENTIALS",
                vars::SNAPCRAFT_STORE_CREDENTIALS,
            ))),
    }
}

pub(crate) const COMPLIANCE_REPORT_PATH: &str = "compliance-report-${GITHUB_REF_NAME}.md";
pub(crate) const COMPLIANCE_REPORT_ARTIFACT_PATH: &str =
    "compliance-report-${{ github.ref_name }}.md";
pub(crate) const COMPLIANCE_STEP_ID: &str = "run-compliance-check";
const NEEDS_REVIEW_PULLS_URL: &str = "https://github.com/orion-agents/orion-studio/pulls?q=is%3Apr+is%3Aclosed+label%3A%22PR+state%3Aneeds+review%22";

pub(crate) enum ComplianceContext {
    Release { non_blocking_outcome: JobOutput },
    ReleaseNonBlocking,
    Scheduled { tag_source: StepOutput },
}

impl ComplianceContext {
    fn tag_source(&self) -> Option<&StepOutput> {
        match self {
            ComplianceContext::Scheduled { tag_source } => Some(tag_source),
            _ => None,
        }
    }
}

pub(crate) fn add_compliance_steps(
    job: gh_workflow::Job,
    context: ComplianceContext,
) -> (gh_workflow::Job, StepOutput) {
    fn run_compliance_check(context: &ComplianceContext) -> (Step<Run>, StepOutput) {
        let job = named::bash(
            formatdoc! {r#"
                cargo xtask compliance version {target} --report-path "{COMPLIANCE_REPORT_PATH}"
                "#,
                target = if context.tag_source().is_some() { r#""$LATEST_TAG" --branch main"# } else { r#""$GITHUB_REF_NAME""# },
            }
        )
        .id(COMPLIANCE_STEP_ID)
        .add_env((
            "GITHUB_APP_ID",
            vars::ORION_STUDIO_AUTOMATION_APP_ID,
        ))
        .add_env((
            "GITHUB_APP_KEY",
            vars::ORION_STUDIO_AUTOMATION_APP_PRIVATE_KEY,
        ))
        .add_env((
            "ORION_STUDIO_AUTOMATION_BOT_LOGIN",
            vars::ORION_STUDIO_AUTOMATION_BOT_LOGIN,
        ))
        .add_env((
            "ORION_STUDIO_AUTOMATION_GIT_EMAIL",
            vars::ORION_STUDIO_AUTOMATION_GIT_EMAIL,
        ))
        .add_env((
            "ORION_STUDIO_AUTOMATION_GIT_NAME",
            vars::ORION_STUDIO_AUTOMATION_GIT_NAME,
        ))
        .add_env(("ORION_STUDIO_RELEASE_COMPLIANCE", "1"))
        .when_some(context.tag_source(), |step, tag_source| {
            step.add_env(("LATEST_TAG", tag_source.to_string()))
        })
        .when(
            matches!(
                context,
                ComplianceContext::Scheduled { .. } | ComplianceContext::ReleaseNonBlocking
            ),
            |step| step.continue_on_error(true),
        );

        let result = StepOutput::new_unchecked(&job, "outcome");
        (job, result)
    }

    let upload_step = upload_artifact(COMPLIANCE_REPORT_ARTIFACT_PATH)
        .if_condition(Expression::new("always()"))
        .when(
            matches!(context, ComplianceContext::Release { .. }),
            |step| step.overwrite(true),
        );

    let (success_prefix, failure_prefix) = match context {
        ComplianceContext::Release { .. } => {
            ("✅ Compliance check passed", "❌ Compliance check failed")
        }
        ComplianceContext::ReleaseNonBlocking => (
            "✅ Compliance check passed",
            "❌ Preliminary compliance check failed (but this can still be fixed while the builds are running!)",
        ),
        ComplianceContext::Scheduled { .. } => (
            "✅ Scheduled compliance check passed",
            "⚠️ Scheduled compliance check failed",
        ),
    };

    let script = formatdoc! {r#"
        if [ "$COMPLIANCE_OUTCOME" == "success" ]; then
            STATUS="{success_prefix} for $COMPLIANCE_TAG"
            MESSAGE=$(printf "%s\n\nReport: %s" "$STATUS" "$ARTIFACT_URL")
        else
            STATUS="{failure_prefix} for $COMPLIANCE_TAG"
            MESSAGE=$(printf "%s\n\nReport: %s\nPRs needing review: %s" "$STATUS" "$ARTIFACT_URL" "{NEEDS_REVIEW_PULLS_URL}")
        fi

        curl -X POST -H 'Content-type: application/json' \
            --data "$(jq -n --arg text "$MESSAGE" '{{"text": $text}}')" \
            "$SLACK_WEBHOOK"
        "#,
    };

    let notification_step = Step::new("send_compliance_slack_notification")
        .run(&script)
        .if_condition(match &context {
            ComplianceContext::Release {
                non_blocking_outcome,
            } => Expression::new(format!(
                "${{{{ failure() || {prior_outcome} != 'success' }}}}",
                prior_outcome = non_blocking_outcome.expr()
            )),
            ComplianceContext::Scheduled { .. } | ComplianceContext::ReleaseNonBlocking => {
                Expression::new("${{ always() }}")
            }
        })
        .add_env(("SLACK_WEBHOOK", vars::SLACK_WEBHOOK_WORKFLOW_FAILURES))
        .add_env((
            "COMPLIANCE_OUTCOME",
            format!("${{{{ steps.{COMPLIANCE_STEP_ID}.outcome }}}}"),
        ))
        .add_env((
            "COMPLIANCE_TAG",
            match &context {
                ComplianceContext::Release { .. } | ComplianceContext::ReleaseNonBlocking => {
                    Context::github().ref_name().to_string()
                }
                ComplianceContext::Scheduled { tag_source } => tag_source.to_string(),
            },
        ))
        .add_env((
            "ARTIFACT_URL",
            format!("{CURRENT_ACTION_RUN_URL}#artifacts"),
        ));

    let (compliance_step, check_result) = run_compliance_check(&context);

    (
        job.add_step(compliance_step)
            .add_step(upload_step)
            .add_step(notification_step)
            .when(
                matches!(context, ComplianceContext::ReleaseNonBlocking),
                |step| step.outputs([("outcome".to_string(), check_result.to_string())]),
            ),
        check_result,
    )
}

fn compliance_check(deps: &[&NamedJob]) -> (NamedJob, JobOutput) {
    let job = release_job(deps)
        .cond(Expression::new(RELEASE_ENABLED_GUARD))
        .runs_on(runners::LINUX_SMALL)
        .add_step(
            steps::checkout_repo()
                .with_full_history()
                .with_ref(Context::github().ref_()),
        )
        .add_step(steps::cache_rust_dependencies_namespace());

    let (compliance_job, check_result) =
        add_compliance_steps(job, ComplianceContext::ReleaseNonBlocking);
    let compliance_job = named::job(compliance_job);
    let check_result = check_result.as_job_output(&compliance_job);

    (compliance_job, check_result)
}

fn validate_release_assets(deps: &[&NamedJob]) -> NamedJob {
    let expected_assets: Vec<String> = assets::all().iter().map(|a| format!("\"{a}\"")).collect();
    let expected_assets_json = format!("[{}]", expected_assets.join(", "));

    let validation_script = formatdoc! {r#"
        EXPECTED_ASSETS='{expected_assets_json}'
        TAG="$GITHUB_REF_NAME"

        ACTUAL_ASSETS=$(gh release view "$TAG" --repo=orion-agents/orion-studio --json assets -q '[.assets[].name]')

        MISSING_ASSETS=$(echo "$EXPECTED_ASSETS" | jq -r --argjson actual "$ACTUAL_ASSETS" '. - $actual | .[]')

        if [ -n "$MISSING_ASSETS" ]; then
            echo "Error: The following assets are missing from the release:"
            echo "$MISSING_ASSETS"
            exit 1
        fi

        echo "All expected assets are present in the release."
        "#,
    };

    named::job(
        dependant_job(deps)
            .runs_on(runners::LINUX_SMALL)
            // The release is still a draft at this point, and draft releases are
            // only visible to tokens with write access to repository contents.
            .permissions(Permissions::default().contents(Level::Write))
            .add_step(
                named::bash(&validation_script).add_env(("GITHUB_TOKEN", vars::GITHUB_TOKEN)),
            ),
    )
}

fn release_compliance_check(deps: &[&NamedJob], non_blocking_outcome: JobOutput) -> NamedJob {
    let job = dependant_job(deps)
        .cond(Expression::new(RELEASE_ENABLED_GUARD))
        .runs_on(runners::LINUX_LARGE)
        .add_step(
            steps::checkout_repo()
                .with_full_history()
                .with_ref(Context::github().ref_()),
        )
        .add_step(steps::cache_rust_dependencies_namespace());

    let (job, _) = add_compliance_steps(
        job,
        ComplianceContext::Release {
            non_blocking_outcome,
        },
    );

    named::job(job)
}

fn auto_release_preview(deps: &[&NamedJob]) -> (NamedJob, JobOutput) {
    fn auto_release_preview(token: &StepOutput) -> Step<Run> {
        named::bash(indoc::indoc! {r#"
            tag="$GITHUB_REF_NAME"
            release_published=false

            if [[ ! "$tag" =~ ^v([0-9]+)\.([0-9]+)\.([0-9]+)-pre$ ]]; then
                echo "::error::expected preview release tag in the form vMAJOR.MINOR.PATCH-pre, got $tag"
                exit 1
            fi

            major="${BASH_REMATCH[1]}"
            minor="${BASH_REMATCH[2]}"
            should_release=true

            released_preview="$(script/get-released-version preview)"
            if [[ -z "$released_preview" || "$released_preview" == "null" ]]; then
                echo "::error::could not determine released preview version"
                exit 1
            fi

            released_preview_major="$(echo "$released_preview" | cut -d. -f1)"
            released_preview_minor="$(echo "$released_preview" | cut -d. -f2)"

            if [[ "$released_preview_major" != "$major" || "$released_preview_minor" != "$minor" ]]; then
                should_release=false
                echo "Leaving $tag as a draft because it is the first preview release for v${major}.${minor}.x"
            fi

            if [[ "$should_release" == "true" ]]; then
                gh release edit "$tag" --repo=orion-agents/orion-studio --draft=false
                release_published=true
            fi

            echo "release_published=$release_published" >> "$GITHUB_OUTPUT"
        "#})
        .id("auto-release-preview")
        .add_env(("GITHUB_TOKEN", token))
    }

    let (authenticate, token) = steps::authenticate_as_orion_automation()
        .for_repository(steps::RepositoryTarget::current())
        .with_permissions([(steps::TokenPermissions::Contents, Level::Write)])
        .into();
    let auto_release_preview_step = auto_release_preview(&token);
    let release_published = StepOutput::new(&auto_release_preview_step, "release_published");

    let job = named::job(
        dependant_job(deps)
            .runs_on(runners::LINUX_SMALL)
            .cond(Expression::new(format!(
                "{RELEASE_ENABLED_GUARD} && startsWith(github.ref, 'refs/tags/v') && endsWith(github.ref, '-pre')"
            )))
            .add_step(authenticate)
            .add_step(
                steps::checkout_repo()
                    .with_token(&token)
                    .with_ref(Context::github().ref_()),
            )
            .add_step(auto_release_preview_step)
            .outputs([(
                release_published.name.to_owned(),
                release_published.to_string(),
            )]),
    );
    let release_published = release_published.as_job_output(&job);
    (job, release_published)
}

pub(crate) fn download_workflow_artifacts() -> DownloadArtifactStep {
    steps::download_artifact().path("./artifacts/")
}

pub(crate) fn prep_release_artifacts() -> Step<Run> {
    let mut script_lines = vec!["mkdir -p release-artifacts/\n".to_string()];
    for asset in assets::all() {
        let mv_command = format!("mv ./artifacts/{asset}/{asset} release-artifacts/{asset}");
        script_lines.push(mv_command)
    }

    named::bash(&script_lines.join("\n"))
}

fn upload_release_assets(deps: &[&NamedJob], bundle: &ReleaseBundleJobs) -> NamedJob {
    let mut deps = deps.to_vec();
    deps.extend(bundle.jobs());

    named::job(
        dependant_job(&deps)
            .cond(Expression::new(RELEASE_ENABLED_GUARD))
            .runs_on(runners::LINUX_MEDIUM)
            .permissions(Permissions::default().contents(Level::Write))
            .add_step(download_workflow_artifacts())
            .add_step(steps::script("ls -lR ./artifacts"))
            .add_step(prep_release_artifacts())
            .add_step(
                steps::script("gh release upload \"$GITHUB_REF_NAME\" --repo=orion-agents/orion-studio release-artifacts/*")
                    .add_env(("GITHUB_TOKEN", vars::GITHUB_TOKEN)),
            ),
    )
}

fn create_draft_release(deps: &[&NamedJob]) -> NamedJob {
    fn generate_release_notes() -> Step<Run> {
        named::bash(
            r#"node --redirect-warnings=/dev/null ./script/draft-release-notes "$RELEASE_VERSION" "$RELEASE_CHANNEL" > target/release-notes.md"#,
        )
    }

    fn create_release(token: StepOutput) -> Step<Run> {
        named::bash("script/create-draft-release target/release-notes.md")
            .add_env(("GITHUB_TOKEN", token.to_string()))
    }

    let (authenticate_step, token) = steps::authenticate_as_orion_automation()
        .for_repository(steps::RepositoryTarget::current())
        .with_permissions([(TokenPermissions::Contents, Level::Write)])
        .into();

    named::job(
        release_job(deps)
            .cond(Expression::new(RELEASE_ENABLED_GUARD))
            .runs_on(runners::LINUX_SMALL)
            // We need to fetch more than one commit so that `script/draft-release-notes`
            // is able to diff between the current and previous tag.
            //
            // 25 was chosen arbitrarily.
            .add_step(authenticate_step)
            .add_step(
                steps::checkout_repo()
                    .with_custom_fetch_depth(25)
                    .with_ref(Context::github().ref_()),
            )
            .add_step(steps::script("script/determine-release-channel"))
            .add_step(create_sentry_release())
            .add_step(steps::script("mkdir -p target/"))
            .add_step(generate_release_notes())
            .add_step(create_release(token)),
    )
}

pub(crate) fn push_release_update_notification(
    create_draft_release_job: &NamedJob,
    upload_assets_job: &NamedJob,
    validate_assets_job: &NamedJob,
    compliance_job: &NamedJob,
    auto_release_preview: &NamedJob,
    auto_release_published: &JobOutput,
    test_jobs: &[&NamedJob],
    bundle_jobs: &ReleaseBundleJobs,
) -> NamedJob {
    fn env_name(name: &str) -> String {
        format!("RESULT_{}", name.to_uppercase())
    }

    let all_job_names: Vec<&str> = test_jobs
        .iter()
        .map(|j| j.name.as_ref())
        .chain(bundle_jobs.jobs().into_iter().map(|j| j.name.as_ref()))
        .collect();

    let env_entries = [
        (
            "DRAFT_RESULT".into(),
            format!("${{{{ needs.{}.result }}}}", create_draft_release_job.name),
        ),
        (
            "UPLOAD_RESULT".into(),
            format!("${{{{ needs.{}.result }}}}", upload_assets_job.name),
        ),
        (
            "VALIDATE_RESULT".into(),
            format!("${{{{ needs.{}.result }}}}", validate_assets_job.name),
        ),
        (
            "COMPLIANCE_RESULT".into(),
            format!("${{{{ needs.{}.result }}}}", compliance_job.name),
        ),
        (
            "AUTO_RELEASE_RESULT".into(),
            format!("${{{{ needs.{}.result }}}}", auto_release_preview.name),
        ),
        (
            "AUTO_RELEASE_PUBLISHED".into(),
            auto_release_published.to_string(),
        ),
        ("RUN_URL".into(), CURRENT_ACTION_RUN_URL.to_string()),
        ("TAG".into(), Context::github().ref_name().to_string()),
    ]
    .into_iter()
    .chain(
        all_job_names
            .iter()
            .map(|name| (env_name(name), format!("${{{{ needs.{name}.result }}}}"))),
    );

    let failure_checks = all_job_names
        .iter()
        .map(|name| {
            format!(
                "if [ \"${env_name}\" == \"failure\" ];then FAILED_JOBS=\"$FAILED_JOBS {name}\"; fi",
                    env_name = env_name(name)
            )
        })
        .collect::<Vec<_>>()
        .join("\n        ");

    let notification_script = formatdoc! {r#"
        if [ "$DRAFT_RESULT" == "failure" ]; then
            echo "❌ Draft release creation failed for $TAG: $RUN_URL"
        else
            RELEASE_URL=$(gh release view "$TAG" --repo=orion-agents/orion-studio --json url -q '.url')
            if [ "$UPLOAD_RESULT" == "failure" ]; then
                echo "❌ Release asset upload failed for $TAG: $RELEASE_URL"
            elif [ "$UPLOAD_RESULT" == "cancelled" ] || [ "$UPLOAD_RESULT" == "skipped" ]; then
                FAILED_JOBS=""
                {failure_checks}
                FAILED_JOBS=$(echo "$FAILED_JOBS" | xargs)
                if [ "$UPLOAD_RESULT" == "cancelled" ]; then
                    if [ -n "$FAILED_JOBS" ]; then
                        echo "❌ Release job for $TAG was cancelled, most likely because tests \`$FAILED_JOBS\` failed: $RUN_URL"
                    else
                        echo "❌ Release job for $TAG was cancelled: $RUN_URL"
                    fi
                else
                    if [ -n "$FAILED_JOBS" ]; then
                        echo "❌ Tests \`$FAILED_JOBS\` for $TAG failed: $RUN_URL"
                    else
                        echo "❌ Tests for $TAG failed: $RUN_URL"
                    fi
                fi
            elif [ "$COMPLIANCE_RESULT" == "failure" ]; then
                # We already notify within that job
                echo ""
            elif [ "$VALIDATE_RESULT" == "failure" ]; then
                echo "❌ Release validation failed for $TAG: missing assets: $RUN_URL"
            elif [ "$AUTO_RELEASE_RESULT" == "failure" ]; then
                echo "❌ Auto release failed for $TAG: $RUN_URL"
            elif [ "$AUTO_RELEASE_RESULT" == "success" ] && [ "$AUTO_RELEASE_PUBLISHED" == "true" ]; then
                echo "✅ Release $TAG was auto-released successfully: $RELEASE_URL"
            else
                echo "👀 Release $TAG sitting freshly baked in the oven and waiting to be published: $RELEASE_URL"
            fi
        fi
        "#,
    };

    let mut all_deps: Vec<&NamedJob> = vec![
        create_draft_release_job,
        upload_assets_job,
        validate_assets_job,
        compliance_job,
        auto_release_preview,
    ];
    all_deps.extend(test_jobs.iter().copied());
    all_deps.extend(bundle_jobs.jobs());

    let mut job = dependant_job(&all_deps)
        .runs_on(runners::LINUX_SMALL)
        .cond(Expression::new(format!(
            "{RELEASE_ENABLED_GUARD} && always()"
        )));

    for step in notify_slack(MessageType::Evaluated {
        script: notification_script,
        env: env_entries.collect(),
    }) {
        job = job.add_step(step);
    }
    named::job(job)
}

pub(crate) fn notify_on_failure(deps: &[&NamedJob]) -> NamedJob {
    let failure_message = format!("❌ ${{{{ github.workflow }}}} failed: {CURRENT_ACTION_RUN_URL}");

    let mut job = dependant_job(deps)
        .runs_on(runners::LINUX_SMALL)
        .cond(Expression::new("failure()"));

    for step in notify_slack(MessageType::Static(failure_message)) {
        job = job.add_step(step);
    }
    named::job(job)
}

pub(crate) enum MessageType {
    Static(String),
    Evaluated {
        script: String,
        env: Vec<(String, String)>,
    },
}

enum MessageSource {
    String(String),
    StepOutput(StepOutput),
}

impl MessageSource {
    fn message(self) -> String {
        match self {
            MessageSource::String(string) => string,
            MessageSource::StepOutput(output) => output.to_string(),
        }
    }
}

fn notify_slack(message: MessageType) -> Vec<Step<Run>> {
    match message {
        MessageType::Static(message) => vec![send_slack_message(MessageSource::String(message))],
        MessageType::Evaluated { script, env } => {
            let (generate_step, generated_message) = generate_slack_message(script, env);

            vec![
                generate_step,
                send_slack_message(MessageSource::StepOutput(generated_message)),
            ]
        }
    }
}

fn generate_slack_message(
    expression: String,
    env: Vec<(String, String)>,
) -> (Step<Run>, StepOutput) {
    let script = formatdoc! {r#"
        MESSAGE=$({expression})
        echo "message=$MESSAGE" >> "$GITHUB_OUTPUT"
        "#
    };
    let mut generate_step = named::bash(&script)
        .id("generate-webhook-message")
        .add_env(("GH_TOKEN", Context::github().token()));

    for (name, value) in env {
        generate_step = generate_step.add_env((name, value));
    }

    let output = StepOutput::new(&generate_step, "message");

    (generate_step, output)
}

fn send_slack_message(message_source: MessageSource) -> Step<Run> {
    named::bash(
        r#"curl -X POST -H 'Content-type: application/json' --data "$(jq -n --arg text "$SLACK_MESSAGE" '{"text": $text}')" "$SLACK_WEBHOOK""#
    )
    .map(|this| match &message_source {
        MessageSource::String(_) => this,
        MessageSource::StepOutput(output) => this
            .if_condition(Expression::new(format!("{message} != ''", message = output.expr()))),
    })
    .add_env(("SLACK_WEBHOOK", vars::SLACK_WEBHOOK_WORKFLOW_FAILURES))
    .add_env(("SLACK_MESSAGE", message_source.message()))
}

#[cfg(test)]
mod tests {
    use anyhow::{Context as _, Result, ensure};
    use serde_yaml::{Mapping, Value};

    use super::*;

    fn yaml_key(key: &str) -> Value {
        Value::String(key.to_owned())
    }

    fn generated_jobs() -> Result<Mapping> {
        let content = release()
            .to_string()
            .map_err(|error| anyhow::anyhow!("Unable to serialize release workflow: {error:?}"))?;
        let mut workflow: Value =
            serde_yaml::from_str(&content).context("Unable to parse generated release workflow")?;
        add_production_environments(&mut workflow)?;
        workflow
            .as_mapping()
            .and_then(|workflow| workflow.get(&yaml_key("jobs")))
            .and_then(Value::as_mapping)
            .cloned()
            .context("Generated release workflow has no jobs mapping")
    }

    fn job_condition<'a>(jobs: &'a Mapping, job_id: &str) -> Result<&'a str> {
        jobs.get(&yaml_key(job_id))
            .and_then(Value::as_mapping)
            .and_then(|job| job.get(&yaml_key("if")))
            .and_then(Value::as_str)
            .with_context(|| format!("Generated release job {job_id:?} has no condition"))
    }

    fn job_environment<'a>(jobs: &'a Mapping, job_id: &str) -> Result<&'a str> {
        jobs.get(&yaml_key(job_id))
            .and_then(Value::as_mapping)
            .and_then(|job| job.get(&yaml_key("environment")))
            .and_then(Value::as_str)
            .with_context(|| {
                format!("Generated release job {job_id:?} has no job-level environment")
            })
    }

    #[test]
    fn stable_release_trigger_excludes_bootstrap_preview_tags() -> Result<()> {
        let content = release()
            .to_string()
            .map_err(|error| anyhow::anyhow!("Unable to serialize release workflow: {error:?}"))?;
        let workflow: Value =
            serde_yaml::from_str(&content).context("Unable to parse generated release workflow")?;
        let tag_patterns = workflow
            .as_mapping()
            .and_then(|workflow| workflow.get(&yaml_key("on")))
            .and_then(Value::as_mapping)
            .and_then(|on| on.get(&yaml_key("push")))
            .and_then(Value::as_mapping)
            .and_then(|push| push.get(&yaml_key("tags")))
            .and_then(Value::as_sequence)
            .context("Generated release workflow has no push tag patterns")?;
        let tag_patterns = tag_patterns
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .context("Generated release workflow has a non-string push tag pattern")?;

        ensure!(
            tag_patterns == ["v*", "!v*-pre"],
            "Stable release workflow must not run for bootstrap preview tags"
        );

        Ok(())
    }

    #[test]
    fn release_writes_and_notifications_require_explicit_enablement() -> Result<()> {
        let jobs = generated_jobs()?;

        for job_id in [
            "validate_release_ref",
            "create_draft_release",
            "compliance_check",
            "upload_release_assets",
            "release_compliance_check",
        ] {
            ensure!(
                job_condition(&jobs, job_id)? == RELEASE_ENABLED_GUARD,
                "{job_id} is not fail-closed on ORION_STUDIO_RELEASE_ENABLED"
            );
        }

        ensure!(
            job_condition(&jobs, "auto_release_preview")?
                == format!(
                    "{RELEASE_ENABLED_GUARD} && startsWith(github.ref, 'refs/tags/v') && endsWith(github.ref, '-pre')"
                ),
            "Preview publication lost its release enablement or tag guard"
        );
        ensure!(
            job_condition(&jobs, "push_release_update_notification")?
                == format!("{RELEASE_ENABLED_GUARD} && always()"),
            "Release announcement lost its release enablement or terminal status guard"
        );

        Ok(())
    }

    #[test]
    fn release_side_effect_jobs_use_the_protected_production_environment() -> Result<()> {
        let jobs = generated_jobs()?;

        for job_id in PRODUCTION_SIDE_EFFECT_JOBS {
            ensure!(
                job_environment(&jobs, job_id)? == production_environment::PRODUCTION_ENVIRONMENT,
                "{job_id} is not protected by the production environment"
            );
        }

        Ok(())
    }
}
