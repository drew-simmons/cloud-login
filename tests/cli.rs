#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const BINARY: &str = env!("CARGO_BIN_EXE_cloud-login");
const DEV_ID: &str = "11111111-1111-1111-1111-111111111111";
const ODD_ID: &str = "22222222-2222-2222-2222-222222222222";
const ODD_NAME: &str = "Drew's $(touch pwned) sub";
const ECR: &str = "123456789012.dkr.ecr.us-east-1.amazonaws.com";

const AWS: &str = r#"
case "$1 $2" in
  "configure list-profiles") printf 'dev\nprod\n' ;;
  "sts get-caller-identity")
    if [ -f "$FAKE/aws-expired" ]; then echo "ExpiredToken" >&2; exit 1; fi
    echo '{"Account":"123456789012","Arn":"arn:aws:sts::123456789012:assumed-role/Developer/drew"}' ;;
  "sso login") echo "browser text"; /bin/rm -f "$FAKE/aws-expired" ;;
  "ecr get-login-password")
    if [ -f "$FAKE/ecr-denied" ]; then echo "AccessDenied" >&2; exit 1; fi
    echo "aws-token" ;;
  *) exit 1 ;;
esac
"#;

const AZ: &str = r#"
case "$1 $2" in
  "login --output")
    if [ -f "$FAKE/az-denied" ]; then exit 1; fi
    /bin/cp "$HOME/.azure/azureProfile.json" "$AZURE_CONFIG_DIR/azureProfile.json" ;;
  "account set") ;;
  "account get-access-token")
    if [ -f "$FAKE/az-offline" ]; then echo "Max retries exceeded" >&2; exit 1; fi
    if [ -f "$FAKE/az-expired" ]; then /bin/rm "$FAKE/az-expired"; echo "AADSTS700082: expired" >&2; exit 1; fi
    echo "2030-01-01" ;;
  "acr list") echo "images.azurecr.io" ;;
  "acr login") echo "azure-token" ;;
  *) exit 1 ;;
esac
"#;

const GCLOUD: &str = r#"
case "$1 $2 $3" in
  "auth print-access-token ")
    if [ -f "$FAKE/gcloud-expired" ]; then echo "Please run: gcloud auth login" >&2; exit 1; fi
    echo "google-token" ;;
  "auth login --force") /bin/rm -f "$FAKE/gcloud-expired" ;;
  "auth application-default login")
    if [ -f "$FAKE/adc-denied" ]; then exit 1; fi
    echo "{}" > "$CLOUDSDK_CONFIG/application_default_credentials.json"
    /bin/rm -f "$FAKE/adc-expired" ;;
  "auth application-default print-access-token")
    if [ -f "$FAKE/adc-expired" ]; then echo "invalid_grant" >&2; exit 1; fi
    echo "adc-token" ;;
  *) exit 1 ;;
esac
"#;

const DOCKER: &str = r#"
read -r token
echo "docker-token $token" >> "$FAKE/log"
if [ -f "$FAKE/docker-denied" ]; then echo "denied" >&2; exit 1; fi
"#;

const HELM: &str = r#"
case "$*" in
  env) echo "HELM_REGISTRY_CONFIG=\"$HOME/helm.json\"" ;;
  "registry logout "*) /bin/rm -f "$FAKE/helm-duplicate" ;;
  *)
    read -r token
    echo "helm-token $token" >> "$FAKE/log"
    if [ -f "$FAKE/helm-duplicate" ]; then echo "item exists (-25299)" >&2; exit 1; fi ;;
esac
"#;

struct World {
    root: PathBuf,
}

impl World {
    fn new(clis: &[&str]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("cloud-login-test-{}-{number}", std::process::id());
        let world = Self {
            root: std::env::temp_dir().join(name),
        };
        fs::create_dir_all(world.path("bin")).unwrap();
        fs::create_dir_all(world.path("tmp")).unwrap();
        symlink(BINARY, world.path("bin/cloud-login")).unwrap();
        for tool in ["mktemp", "rm", "env"] {
            let source = ["/bin", "/usr/bin"]
                .map(|directory| Path::new(directory).join(tool))
                .into_iter()
                .find(|path| path.is_file())
                .unwrap();
            symlink(source, world.path("bin").join(tool)).unwrap();
        }
        for cli in clis {
            world.install(cli);
        }
        world.write_configuration();
        world
    }

    fn all() -> Self {
        Self::new(&["aws", "az", "gcloud"])
    }

    fn write_configuration(&self) {
        self.write(
            "home/.aws/config",
            "[profile dev]\nregion=us-east-1\nsso_session=company\n[profile prod]\n",
        );
        let subscription = |id: &str, name: &str, kind: &str| {
            json!({"id": id, "name": name, "tenantId": "tenant-1", "environmentName": "AzureCloud",
                "user": {"name": "drew@example.com", "type": kind}})
        };
        let profile = json!({"subscriptions": [
            subscription(DEV_ID, "dev", "user"),
            subscription(ODD_ID, ODD_NAME, "user"),
            subscription("33333333", "robot", "servicePrincipal"),
        ]});
        self.write(
            "home/.azure/azureProfile.json",
            &format!("\u{feff}{profile}"),
        );
        self.write(
            "home/.config/gcloud/configurations/config_lab",
            "[core]\naccount = drew@example.com\nproject = demo\n[compute]\nregion = us-east1\n",
        );
        self.write(
            "home/.config/gcloud/configurations/config_ci",
            "[core]\naccount = ci@demo.iam.gserviceaccount.com\n",
        );
    }

    fn install(&self, cli: &str) {
        let script = match cli {
            "aws" => AWS,
            "az" => AZ,
            "gcloud" => GCLOUD,
            "docker" => DOCKER,
            "helm" => HELM,
            _ => "read -r registry\n",
        };
        let log = format!("#!/bin/sh\necho \"{cli} $*\" >> \"$FAKE/log\"\n{script}");
        let name = format!("bin/{cli}");
        self.write(&name, &log);
        fs::set_permissions(self.path(&name), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn log(&self) -> String {
        fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("TMPDIR", self.path("tmp"))
            .env("CLOUD_LOGIN_HOME", self.path("state"))
            .env("FAKE", &self.root)
            .current_dir(&self.root);
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        command
    }

    fn run_with(&self, variables: &[(&str, &str)], args: &[&str]) -> Output {
        self.command(BINARY)
            .envs(variables.iter().copied())
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        self.ok_with(&[], args)
    }

    fn ok_with(&self, variables: &[(&str, &str)], args: &[&str]) -> String {
        let output = self.run_with(variables, args);
        assert!(output.status.success(), "{args:?}: {}", stderr(&output));
        String::from_utf8(output.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }

    fn fails(&self, args: &[&str]) -> String {
        self.fails_with(&[], args)
    }

    fn fails_with(&self, variables: &[(&str, &str)], args: &[&str]) -> String {
        let output = self.run_with(variables, args);
        assert!(!output.status.success(), "{args:?} succeeded");
        stderr(&output)
    }

    fn shell(&self, shell: &str, script: &str) -> Option<String> {
        let program = ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"]
            .map(|directory| Path::new(directory).join(shell))
            .into_iter()
            .find(|path| path.is_file())?;
        let output = self
            .command(program.to_str().unwrap())
            .args(["-c", script])
            .output()
            .unwrap();
        assert!(output.status.success(), "{shell}: {}", stderr(&output));
        Some(String::from_utf8(output.stdout).unwrap())
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn every_combination_of_providers_works() {
    let all = [("aws", "aws"), ("az", "azure"), ("gcloud", "gcp")];
    for mask in 0..8 {
        let (installed, missing): (Vec<_>, Vec<_>) = all
            .into_iter()
            .enumerate()
            .partition(|(index, _)| mask & (1 << index) != 0);
        let clis: Vec<&str> = installed.iter().map(|(_, (cli, _))| *cli).collect();
        let world = World::new(&clis);
        world.write(
            "state/state",
            &format!("active=aws:dev\nactive=azure:{DEV_ID}\nactive=gcp:lab\n"),
        );
        let environment = world.ok(&["env", "zsh"]);
        let markers = [
            "AWS_PROFILE",
            "AZURE_CONFIG_DIR",
            "CLOUDSDK_ACTIVE_CONFIG_NAME",
        ];
        for (index, marker) in markers.iter().enumerate() {
            assert_eq!(environment.contains(marker), mask & (1 << index) != 0);
        }
        if mask == 0 {
            assert!(world.fails(&["list"]).contains("no cloud CLI"));
            assert!(world.fails(&["doctor"]).contains("blocking"));
            continue;
        }
        let listed = world.json(&["list", "--json"]);
        for (_, (_, provider)) in &installed {
            assert!(
                listed
                    .to_string()
                    .contains(&format!("\"provider\":\"{provider}\""))
            );
        }
        let doctor = world.run_with(&[], &["doctor", "--json"]);
        let checks: Value = serde_json::from_slice(&doctor.stdout).unwrap();
        for (_, (cli, provider)) in &missing {
            assert!(
                !listed
                    .to_string()
                    .contains(&format!("\"provider\":\"{provider}\""))
            );
            let error = world.fails(&[&format!("{provider}:dev")]);
            assert!(error.contains(&format!("(`{cli}`) was not found in PATH")));
        }
        let optional = checks
            .as_array()
            .unwrap()
            .iter()
            .filter(|check| check["detail"] == "not installed (optional)")
            .count();
        assert_eq!(optional, missing.len());
    }
}

#[test]
fn provider_variable_excludes_installed_clis() {
    let world = World::all();
    world.write(
        "state/state",
        "current=azure:x\nprevious=azure:y\nrecent=gcp:lab\nrecent=aws:dev\n",
    );
    let only_aws = [("CLOUD_LOGIN_PROVIDERS", "aws")];
    assert!(
        !world
            .ok_with(&only_aws, &["list", "--json"])
            .contains("azure")
    );
    world.ok_with(&only_aws, &["doctor", "aws:dev"]);
    let error = world.fails_with(&only_aws, &["azure:dev"]);
    assert!(error.contains("disabled by CLOUD_LOGIN_PROVIDERS"));
    let output = world.run_with(&only_aws, &["-"]);
    assert!(stderr(&output).contains("skipped previous target azure:y"));
    assert!(output.status.success());
    assert!(!world.log().contains("az ") && !world.log().contains("gcloud "));

    let error = world.fails_with(&[("CLOUD_LOGIN_PROVIDERS", "oracle")], &["list"]);
    assert!(error.contains("unknown provider 'oracle'"));
    let aws_only_cli = World::new(&["aws"]);
    let azure = [("CLOUD_LOGIN_PROVIDERS", "azure")];
    assert!(
        aws_only_cli
            .fails_with(&azure, &["list"])
            .contains("install `az`")
    );
    let output = aws_only_cli.run_with(&azure, &["doctor"]);
    assert!(String::from_utf8_lossy(&output.stdout).contains("`az` was not found"));
}

#[test]
fn resolves_names_across_providers() {
    let world = World::all();
    let error = world.fails(&["dev"]);
    assert!(error.contains("aws:dev, azure:dev"), "{error}");
    assert!(world.fails(&["aws:dve"]).contains("did you mean 'aws:dev'"));
    for provider in ["aws", "azure", "google", "gcp:"] {
        assert!(world.fails(&[provider]).contains("requires a terminal"));
        let error = world.fails(&["status", provider]);
        assert!(error.contains("no active"), "{error}");
    }
    assert!(world.fails(&[]).contains("requires a terminal"));
    assert!(world.fails(&["-"]).contains("no previous target"));
    assert!(world.fails(&["current"]).contains("no active target"));
    assert!(world.fails(&["login"]).contains("no active target"));
    assert!(
        world
            .fails(&["dev", "current"])
            .contains("cannot be used with a command")
    );
    let names = world.ok(&["list", "--quiet"]);
    assert!(names.lines().any(|name| name == "azure:dev"));
    assert!(names.lines().any(|name| name == "lab"));
    assert!(names.lines().any(|name| name == ODD_NAME));
}

#[test]
fn switches_and_returns_to_the_previous_target_on_another_provider() {
    let world = World::all();
    world.ok(&["aws:dev", "--no-registry"]);
    world.ok(&[DEV_ID, "--no-registry"]);
    let activated = world.json(&["-", "--json", "--no-registry"]);
    assert_eq!(activated["provider"], "aws");
    assert_eq!(activated["account"], "123456789012");
    assert_eq!(world.ok(&["current"]), "aws:dev\nazure:dev\n");
    assert_eq!(world.json(&["current", "--json"])[1]["id"], DEV_ID);
    assert_eq!(world.json(&["status", "azure", "--json"])[0]["id"], DEV_ID);
    let status = world.json(&["status", "--json"]);
    assert_eq!(status[0]["identity"], "Developer/drew");
    assert_eq!(status[1]["identity"], "drew@example.com");
    assert!(world.ok(&["status", "azure:dev"]).contains("azure:dev"));
    world.ok(&["doctor"]);
}

#[test]
fn explains_setup_when_no_provider_has_targets() {
    let world = World::all();
    fs::remove_dir_all(world.path("home")).unwrap();
    world.write("bin/aws", "#!/bin/sh\n");
    let error = world.fails_with(&[("NO_COLOR", "1")], &["list"]);
    let expected = "error: no cloud targets found; run `aws configure sso` or `az login` or `gcloud init` first\n";
    assert_eq!(error, expected);
    world.ok(&["doctor"]);
}

#[test]
fn one_broken_provider_does_not_hide_the_others() {
    let world = World::all();
    world.write("home/.azure/azureProfile.json", "broken");
    let output = world.run_with(&[], &["list"]);
    assert!(output.status.success());
    assert!(stderr(&output).contains("skipped Azure"));
    assert!(world.fails(&["azure:dev"]).contains("could not parse"));
    world.write(
        "state/state",
        &format!("active=azure:{DEV_ID}\nactive=aws:dev\n"),
    );
    assert!(world.ok(&["env", "bash"]).contains("AWS_PROFILE='dev'"));
    assert!(world.fails(&["doctor"]).contains("blocking"));
}

#[test]
fn refreshes_expired_aws_credentials_without_polluting_json() {
    let world = World::all();
    world.write("aws-expired", "");
    assert!(
        world
            .fails(&["status", "aws:dev"])
            .contains("cloud-login login aws:dev")
    );
    assert!(world.fails(&["doctor", "aws:dev"]).contains("blocking"));
    assert!(
        world
            .fails(&["prod"])
            .contains("refresh its credentials manually")
    );
    assert_eq!(world.json(&["aws:dev", "--json"])["name"], "dev");
    assert_eq!(
        world.json(&["login", "aws:dev", "--json", "--no-registry"])["authenticated"],
        true
    );
}

#[test]
fn isolates_each_azure_subscription() {
    let world = World::all();
    world.ok(&["azure:dev", "--no-registry", "--verbose"]);
    let directory = world.path("state/azure").join(DEV_ID);
    let mode = fs::metadata(&directory).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    assert!(
        world
            .log()
            .contains("az login --output none --tenant tenant-1")
    );
    assert!(
        world
            .log()
            .contains(&format!("az account set --subscription {DEV_ID}"))
    );

    world.ok(&["login", "--no-registry"]);
    assert_eq!(world.log().matches("az login ").count(), 2);
    world.write("az-expired", "");
    world.ok(&["azure:dev", "--no-registry"]);
    assert_eq!(world.log().matches("az login ").count(), 3);

    world.write("az-offline", "");
    let error = world.fails(&["azure:dev", "--verbose"]);
    assert!(error.contains("could not reach Azure") && error.contains("Max retries"));
    assert_eq!(world.log().matches("az login ").count(), 3);
    assert!(world.fails(&["robot"]).contains("service principal"));
    world.write("az-denied", "");
    assert!(world.fails(&[ODD_ID]).contains("needs sign-in"));
}

#[test]
fn manages_google_application_default_credentials() {
    let world = World::all();
    world.write("gcloud-expired", "");
    world.ok(&["lab", "--no-registry"]);
    let adc = world.path("state/gcp/lab/application_default_credentials.json");
    assert!(adc.is_file());
    assert!(
        world
            .log()
            .contains("gcloud auth login --force drew@example.com")
    );
    let sign_ins = || world.log().matches("application-default login").count();
    world.ok(&["lab", "--no-registry"]);
    assert_eq!(sign_ins(), 1);
    world.write("adc-expired", "");
    world.ok(&["lab", "--no-registry", "--verbose"]);
    assert_eq!(sign_ins(), 2);
    world.ok(&["login", "lab", "--no-registry"]);
    assert_eq!(sign_ins(), 3);
    world.ok(&["doctor", "lab"]);

    let managed = [("GOOGLE_APPLICATION_CREDENTIALS", adc.to_str().unwrap())];
    assert!(
        world
            .ok_with(&managed, &["env", "zsh"])
            .contains("export GOOGLE_APPLICATION")
    );
    let without = world.ok_with(&managed, &["env", "zsh", "--no-adc"]);
    assert!(without.contains("unset GOOGLE_APPLICATION_CREDENTIALS"));
    let external = [("GOOGLE_APPLICATION_CREDENTIALS", "/mine.json")];
    let untouched = world.ok_with(&external, &["env", "zsh", "--no-adc"]);
    assert!(!untouched.contains("GOOGLE_APPLICATION_CREDENTIALS"));

    world.ok(&["ci", "--no-registry"]);
    world.ok(&["doctor", "ci"]);
    assert!(world.fails(&["login", "ci"]).contains("service account"));
    assert_eq!(sign_ins(), 3);
}

#[test]
fn adc_failure_does_not_undo_the_switch() {
    let world = World::all();
    world.write("adc-denied", "");
    let output = world.run_with(&[], &["lab", "--no-registry"]);
    assert!(output.status.success());
    assert!(stderr(&output).contains("warning:"));
    assert_eq!(world.ok(&["current"]), "gcp:lab\n");
    world.ok(&["doctor", "lab"]);
}

#[test]
fn sends_each_registry_only_its_own_token() {
    let world = World::all();
    let output = world.run_with(&[], &["aws:dev"]);
    assert!(stderr(&output).contains("Docker and Helm are not installed"));
    world.install("docker");
    world.install("helm");
    for (target, host, token) in [
        ("aws:dev", ECR, "aws-token"),
        ("azure:dev", "images.azurecr.io", "azure-token"),
        ("gcp:lab", "us-east1-docker.pkg.dev", "google-token"),
    ] {
        let _ = fs::remove_file(world.path("log"));
        world.ok(&[target]);
        let log = world.log();
        assert!(log.contains(&format!("docker login {host} ")), "{log}");
        assert!(
            log.contains(&format!("helm registry login {host} ")),
            "{log}"
        );
        assert!(log.contains(&format!("docker-token {token}\n")), "{log}");
        assert!(log.contains(&format!("helm-token {token}\n")), "{log}");
    }
    let error = world.fails(&["aws:dev", "-r", "images.azurecr.io"]);
    assert!(error.contains("belongs to Azure"));
    let output = world.run_with(
        &[(
            "CLOUD_LOGIN_AWS_REGISTRIES",
            "210987654321, us-docker.pkg.dev",
        )],
        &["aws:dev"],
    );
    assert!(stderr(&output).contains("belongs to Google Cloud"));
    world.ok(&["login", "aws:dev", "-r", "210987654321"]);
    assert!(
        world
            .log()
            .contains("docker login 210987654321.dkr.ecr.us-east-1")
    );
    world.ok(&["doctor", "aws:dev"]);
}

#[test]
fn recovers_from_registry_client_failures() {
    let world = World::all();
    world.install("docker");
    world.install("helm");
    world.write("helm-duplicate", "");
    world.write("docker-denied", "");
    let error = world.fails(&["login", "aws:dev"]);
    assert!(error.contains("docker login to") && error.contains("denied"));
    assert!(!error.contains("helm login"));
    assert!(world.log().contains(&format!("helm registry logout {ECR}")));
}

#[test]
fn explains_denied_registry_tokens() {
    let world = World::all();
    world.install("docker");
    world.write("ecr-denied", "");
    let error = world.fails(&["login", "aws:dev"]);
    assert!(error.contains("ECR login token: access denied"), "{error}");
    let checks = world.ok(&["doctor", "aws:dev", "--no-registry"]);
    assert!(!checks.contains("Docker helper"));
    let foreign = [("CLOUD_LOGIN_AWS_REGISTRIES", "images.azurecr.io")];
    assert!(
        world
            .ok_with(&foreign, &["doctor", "aws:dev"])
            .contains("belongs to Azure")
    );
}

#[test]
fn uses_credential_helpers_instead_of_tokens() {
    let world = World::all();
    world.install("docker");
    let helpers = json!({"credHelpers": {ECR: "ecr-login", "us-east1-docker.pkg.dev": "gcloud"}});
    world.write("home/.docker/config.json", &helpers.to_string());
    assert!(
        world
            .fails(&["login", "aws:dev"])
            .contains("docker-credential-ecr-login")
    );
    world.install("docker-credential-ecr-login");
    world.install("docker-credential-gcloud");
    world.ok(&["login", "aws:dev"]);
    world.ok(&["login", "lab"]);
    assert!(world.log().contains("docker-credential-gcloud get"));
    assert!(!world.log().contains("docker login"));
    world.ok(&["doctor", "aws:dev"]);
    world.write("home/.docker/config.json", "broken");
    assert!(
        world
            .fails(&["login", "aws:dev"])
            .contains("could not parse")
    );
    world.ok(&["doctor", "aws:dev"]);
}

#[test]
fn posix_hooks_update_only_their_own_shell() {
    for shell in ["bash", "zsh"] {
        let world = World::all();
        let script = format!(
            r#"export AWS_SECRET_ACCESS_KEY=stale
eval "$(cloud-login init {shell})"
cloud-login --quiet aws:dev --no-registry || exit 1
cloud-login --quiet {ODD_ID} --no-registry || exit 1
cloud-login --quiet aws:missing 2>/dev/null && exit 1
cloud-login list >/dev/null || exit 1
echo "$AWS_PROFILE|${{AWS_SECRET_ACCESS_KEY-unset}}|$ARM_SUBSCRIPTION_ID|$CLOUD_LOGIN_CURRENT"
echo "${{AZURE_CONFIG_DIR##*/}}|${{AZURE_EXTENSION_DIR#"$HOME"}}"
"#
        );
        let Some(output) = world.shell(shell, &script) else {
            continue;
        };
        let expected =
            format!("dev|unset|{ODD_ID}|azure:{ODD_ID}\n{ODD_ID}|/.azure/cliextensions\n");
        assert_eq!(output, expected, "{shell}");
        assert_eq!(fs::read_dir(world.path("tmp")).unwrap().count(), 0);
        let restored = format!(
            "eval \"$(cloud-login init {shell})\"; echo \"$AWS_PROFILE|$ARM_SUBSCRIPTION_ID\""
        );
        assert_eq!(
            world.shell(shell, &restored).unwrap(),
            format!("dev|{ODD_ID}\n")
        );
    }
}

#[test]
fn hooks_quote_hostile_profile_names() {
    let name = "it's $(touch pwned)";
    for shell in ["bash", "zsh"] {
        let world = World::all();
        world.write("home/.aws/config", &format!("[profile {name}]\n"));
        let script = format!(
            "eval \"$(cloud-login init {shell})\"; cloud-login -q \"$NAME\" --no-registry; printf %s \"$AWS_PROFILE\""
        );
        let script = format!("NAME='it'\\''s $(touch pwned)'; {script}");
        if let Some(output) = world.shell(shell, &script) {
            assert_eq!(output, name);
            assert!(!world.path("pwned").exists());
        }
    }
}

#[test]
fn fish_hook_updates_the_shell() {
    let world = World::all();
    let script =
        "cloud-login init fish | source; cloud-login -q aws:dev --no-registry; echo $AWS_PROFILE";
    if let Some(output) = world.shell("fish", script) {
        assert_eq!(output, "dev\n");
    }
}

#[test]
fn bash_completion_handles_colons_and_spaces() {
    let world = World::all();
    let script = r#"eval "$(cloud-login completions bash)"
COMP_LINE="cloud-login azure:d" COMP_POINT=19 COMP_WORDS=(cloud-login azure : d) COMP_CWORD=3
_cloud_login; echo "${COMPREPLY[*]}"
COMP_LINE="cloud-login Dr" COMP_POINT=14 COMP_WORDS=(cloud-login Dr) COMP_CWORD=1
_cloud_login; eval "echo ${#COMPREPLY[@]} ${COMPREPLY[0]}"
"#;
    if let Some(output) = world.shell("bash", script) {
        assert_eq!(output, format!("dev\n1 {ODD_NAME}\n"));
    }
    for shell in ["zsh", "fish"] {
        assert!(
            world
                .ok(&["completions", shell])
                .contains("cloud-login list")
        );
        assert!(world.ok(&["init", shell]).contains("CLOUD_LOGIN_ENV_FILE"));
    }
}
