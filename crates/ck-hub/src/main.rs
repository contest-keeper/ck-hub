//! `ck-hub`: runs the Hub server, and makes organizer accounts for it.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use ck_crypto::ConfigSigningKey;
use ck_hub::{
    AcsMailer, AzureBlobs, CodeforcesClient, ConsoleMailer, CosmosAuth, CosmosStore,
    CreateUserError, DEFAULT_RETENTION_DAYS, Delegation, Download, Hub, JudgeKind,
    MIN_PASSWORD_LENGTH, Mailer, NewStick, OrganizationError, PasswordCost, RegisterError,
    Registry, Role, StorageImages, Store, StoreError, VjudgeClient, Watchers, add_member,
    create_user, register_sticks, router,
};
use ck_hub::{
    ContestSizeSettings, Inbox, Ingress, Size, VERSION, ingress_router, link_base, run_contest_size,
};
use clap::{Args, Parser, Subcommand};
use time::OffsetDateTime;

#[derive(Parser)]
#[command(
    name = "ck-hub",
    version = VERSION,
    about = "The Contest Keeper server",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Subcommand)]
enum Command {
    /// Make an account. The password is asked for here and never taken from an argument
    CreateUser(CreateUserArgs),
    /// Make an organization and its first owner, who must have an account
    CreateOrg(CreateOrgArgs),
    /// Make an existing account a member of an organization
    AddMember(AddMemberArgs),
    /// Make an account platform staff, who may make organizations from the page
    MakeStaff(StaffArgs),
    /// Take platform staff away from an account
    RevokeStaff(StaffArgs),
    /// Register the sticks of an admin tool registry file in the database. Safe to run twice
    ImportRegistry(ImportRegistryArgs),
    /// Run the proxy in front of the Hub, which queues what sticks send while the Hub cannot take
    /// it, and shows the status page
    Ingress(IngressArgs),
    /// One run of the job that sets the Hub's size around contests: reads the contests, and changes
    /// the size in Azure only when it differs. Any error keeps the size
    ContestSize(ContestSizeArgs),
}

#[derive(Args)]
struct ContestSizeArgs {
    #[command(flatten)]
    database: DatabaseArgs,
    /// The Azure resource id of the Hub's container app
    #[arg(long, env = "CK_HUB_APP_ID")]
    hub_app_id: String,
    /// Minutes before a contest starts that the bigger size begins
    #[arg(long, env = "CK_LEAD_MINUTES", default_value_t = 30)]
    lead_minutes: i64,
    /// Minutes after a contest ends that the bigger size stays
    #[arg(long, env = "CK_GRACE_MINUTES", default_value_t = 15)]
    grace_minutes: i64,
    #[arg(long, env = "CK_UP_CPU")]
    up_cpu: String,
    #[arg(long, env = "CK_UP_MEMORY")]
    up_memory: String,
    #[arg(long, env = "CK_UP_MIN_REPLICAS")]
    up_min_replicas: u32,
    #[arg(long, env = "CK_DOWN_CPU")]
    down_cpu: String,
    #[arg(long, env = "CK_DOWN_MEMORY")]
    down_memory: String,
    #[arg(long, env = "CK_DOWN_MIN_REPLICAS")]
    down_min_replicas: u32,
}

#[derive(Args)]
struct IngressArgs {
    /// Where to listen
    #[arg(long, env = "CK_LISTEN", default_value = "127.0.0.1:8089")]
    listen: SocketAddr,
    /// The Hub's own address, which requests are passed to
    #[arg(long, env = "CK_HUB_URL")]
    hub_url: String,
    /// The Azure Service Bus queue to keep messages in while the Hub cannot take them
    #[arg(long, env = "CK_QUEUE_URL")]
    queue_url: String,
    /// The secret shared with the Hub, so it believes the client address the proxy sends
    #[arg(long, env = "CK_INGRESS_SECRET", hide_env_values = true)]
    ingress_secret: String,
    /// The blob the status history is kept in, so it survives a restart
    #[arg(long, env = "CK_STATUS_URL")]
    status_url: Option<String>,
    /// The client id of the user-assigned managed identity
    #[arg(long, env = "AZURE_CLIENT_ID")]
    client_id: Option<String>,
}

#[derive(Args)]
struct ServeArgs {
    /// Where to listen. Sticks in a QEMU test machine reach the host as 10.0.2.2
    #[arg(long, env = "CK_LISTEN", default_value = "127.0.0.1:8088")]
    listen: SocketAddr,
    /// A registry file ck-forge writes, read directly. It holds every stick's secret, so keep it
    /// private. Optional when sticks are registered in the database instead
    #[arg(long)]
    registry: Option<PathBuf>,
    #[command(flatten)]
    database: DatabaseArgs,
    /// The secret key the Hub signs stick settings with: the base64 seed that
    /// `cargo run -p ck-crypto --example config_key` prints. Without it Forge cannot get settings signed
    #[arg(long, env = "CK_CONFIG_SIGNING_KEY", hide_env_values = true)]
    config_signing_key: Option<String>,
    /// Base64 of 32 bytes: encrypts the Wi-Fi passwords kept in profiles. Without it none is kept.
    #[arg(long, env = "CK_SECRET_KEY", hide_env_values = true)]
    secret_key: Option<String>,
    /// Versionless Azure Key Vault URL for org-data-kek, which wraps stick and organization keys.
    #[arg(long, env = "CK_ORG_DATA_KEK_URL")]
    org_data_kek_url: Option<String>,
    /// Refuse untagged (version 1) stick signatures on reports and events. Off by default: Wave 6
    /// turns it on when every stick signs with the tag
    #[arg(long, env = "CK_REFUSE_UNTAGGED_SIGNATURES")]
    refuse_untagged_signatures: bool,
    /// A file to add one line to for every heartbeat, accepted or not. No secrets go in it
    #[arg(long)]
    log: Option<PathBuf>,
    /// The Azure Service Bus queue that holds what sticks sent while the Hub could not be reached,
    /// like `https://<namespace>.servicebus.windows.net/<queue>`. Read with the managed identity
    #[arg(long, env = "CK_QUEUE_URL")]
    queue_url: Option<String>,
    /// Optional Azure resource ID of that queue for the organiser health dashboard.
    #[arg(long, env = "CK_QUEUE_RESOURCE_ID")]
    queue_resource_id: Option<String>,
    #[command(flatten)]
    download: DownloadArgs,
    #[command(flatten)]
    codeforces: CodeforcesArgs,
    #[command(flatten)]
    vjudge: VjudgeArgs,
    /// How the Hub sends mail. `console` prints it, links included, and is for a developer's
    /// machine only. `acs` sends through Azure Communication Services (the key is read from the
    /// environment variable `CK_ACS_KEY`). Without this, sign-up and password reset answer 503
    #[arg(long, env = "CK_MAIL", value_enum, requires = "public_url")]
    mail: Option<MailKind>,
    /// With `--mail acs`: the address of the Communication Service, such as
    /// <https://name.communication.azure.com>
    #[arg(long, env = "CK_MAIL_ENDPOINT")]
    mail_endpoint: Option<String>,
    /// With `--mail acs`: the sender, an address of a verified sender domain
    #[arg(long, env = "CK_MAIL_FROM")]
    mail_from: Option<String>,
    /// The secret the proxy in front of this Hub sends, so its client address is believed
    #[arg(long, env = "CK_INGRESS_SECRET", hide_env_values = true)]
    ingress_secret: Option<String>,
    /// The bearer secret the scaler reads `/api/v1/contest-mode` with. Without it that route is 404.
    #[arg(long, env = "CK_CONTEST_MODE_TOKEN", hide_env_values = true)]
    contest_mode_token: Option<String>,
    /// The address people reach this Hub at, for the links in mail, such as
    /// <https://hub-dev.contestkeeper.com>
    #[arg(long, env = "CK_PUBLIC_URL")]
    public_url: Option<String>,
    /// The address the privacy notice and the terms are published under, such as
    /// <https://example.org/legal>: the page and mail link to `/privacy/` and `/terms/`
    /// below it. Without it, there are no such links
    #[arg(long, env = "CK_LEGAL_URL")]
    legal_url: Option<String>,
    /// Where replies to the Hub's mail go; the mail's footer names it too. Empty for none
    #[arg(
        long,
        env = "CK_MAIL_REPLY_TO",
        default_value = "support@contestkeeper.com"
    )]
    mail_reply_to: String,
}

#[derive(Clone, clap::ValueEnum)]
enum MailKind {
    Console,
    Acs,
}

// The field names make the flags `--download-account` and so on, so the shared prefix stays.
#[allow(clippy::struct_field_names)]
#[derive(Args)]
struct DownloadArgs {
    /// The Azure Storage account that holds the downloads. Without it `/download/...` answers 404.
    /// Links are signed with `--download-key` when it is set, otherwise with a user delegation key
    /// of the Hub's managed identity (Azure Container Apps).
    #[arg(long, env = "CK_DOWNLOAD_ACCOUNT")]
    download_account: Option<String>,
    /// The private container inside that account
    #[arg(long, env = "CK_DOWNLOAD_CONTAINER", default_value = "downloads")]
    download_container: String,
    /// The account key the short-lived download links are signed with. Leave it out to use the
    /// managed identity instead, which needs no key.
    #[arg(
        long,
        env = "CK_DOWNLOAD_KEY",
        hide_env_values = true,
        requires = "download_account"
    )]
    download_key: Option<String>,
    /// The client id of the user-assigned managed identity that signs links, when it has one
    #[arg(long, env = "AZURE_CLIENT_ID")]
    storage_client_id: Option<String>,
    /// The private container for recordings uploaded by sticks, in the same account. Recordings are
    /// only accepted when the download account is set
    #[arg(long, env = "CK_RECORDINGS_CONTAINER", default_value = "recordings")]
    recordings_container: String,
    /// How many days a complete recording is kept before it is deleted (1 to 365)
    #[arg(long, env = "CK_RECORDING_RETENTION_DAYS", default_value_t = DEFAULT_RETENTION_DAYS)]
    recording_retention_days: i64,
}

// The field names make the flags `--codeforces-contest` and so on, so the shared prefix stays.
#[allow(clippy::struct_field_names)]
#[derive(Args)]
struct CodeforcesArgs {
    /// Follow this Codeforces contest and keep its submissions
    #[arg(
        long,
        env = "CK_CODEFORCES_CONTEST",
        requires = "codeforces_organization"
    )]
    codeforces_contest: Option<u64>,
    /// The slug of the organization the contest belongs to
    #[arg(
        long,
        env = "CK_CODEFORCES_ORGANIZATION",
        requires = "codeforces_contest"
    )]
    codeforces_organization: Option<String>,
    /// A Codeforces API key, for gyms and group contests. Without it only public contests can be
    /// read. It comes with the secret or not at all
    #[arg(
        long,
        env = "CK_CODEFORCES_KEY",
        hide_env_values = true,
        requires = "codeforces_secret"
    )]
    codeforces_key: Option<String>,
    /// The secret of the API key
    #[arg(
        long,
        env = "CK_CODEFORCES_SECRET",
        hide_env_values = true,
        requires = "codeforces_key"
    )]
    codeforces_secret: Option<String>,
}

// The field names make the flags `--vjudge-contest` and so on, so the shared prefix stays.
#[allow(clippy::struct_field_names)]
#[derive(Args)]
struct VjudgeArgs {
    /// Follow this `VJudge` contest and keep its submissions. `VJudge` needs no key: the list is public
    #[arg(long, env = "CK_VJUDGE_CONTEST", requires = "vjudge_organization")]
    vjudge_contest: Option<u64>,
    /// The slug of the organization the contest belongs to
    #[arg(long, env = "CK_VJUDGE_ORGANIZATION", requires = "vjudge_contest")]
    vjudge_organization: Option<String>,
}

// The field names make the flags `--cosmos-endpoint` and so on, so the shared prefix stays.
#[allow(clippy::struct_field_names)]
#[derive(Args)]
struct DatabaseArgs {
    /// The address of the Cosmos DB account, like `https://ckhub.documents.azure.com:443/`. The Hub
    /// and its commands need it
    #[arg(long, env = "CK_COSMOS_ENDPOINT")]
    cosmos_endpoint: Option<String>,
    /// The Azure region the Hub runs in, like `West Europe`. Required with the Cosmos address
    #[arg(long, env = "CK_COSMOS_REGION")]
    cosmos_region: Option<String>,
    /// The Cosmos DB database
    #[arg(long, env = "CK_COSMOS_DATABASE", default_value = "ckhub")]
    cosmos_database: String,
    /// The Cosmos DB container
    #[arg(long, env = "CK_COSMOS_CONTAINER", default_value = "hub")]
    cosmos_container: String,
    /// The client id of the user-assigned managed identity that signs in to Cosmos DB. Without it
    /// the Hub signs in with the developer tools (`az login`)
    #[arg(long, env = "AZURE_CLIENT_ID")]
    cosmos_client_id: Option<String>,
    /// The account key of the local Cosmos DB emulator. A release build must not enable the
    /// `cosmos-emulator` feature: the real account has keys switched off
    #[cfg(feature = "cosmos-emulator")]
    #[arg(long, env = "CK_COSMOS_KEY", hide_env_values = true)]
    cosmos_key: Option<String>,
}

struct CosmosSettings {
    endpoint: String,
    region: String,
    database: String,
    container: String,
    auth: CosmosAuth,
}

impl DatabaseArgs {
    fn settings(self) -> Result<CosmosSettings, String> {
        let endpoint = self.cosmos_endpoint.filter(|e| !e.trim().is_empty());
        let region = self.cosmos_region.filter(|r| !r.trim().is_empty());
        match endpoint {
            Some(endpoint) => {
                let region = region.ok_or(
                    "CK_COSMOS_ENDPOINT needs CK_COSMOS_REGION (the Azure region the Hub runs in)",
                )?;
                let auth = self
                    .cosmos_client_id
                    .map_or(CosmosAuth::DeveloperTools, |client_id| {
                        CosmosAuth::ManagedIdentity {
                            client_id: Some(client_id),
                        }
                    });
                // The emulator key wins; it exists only in a build made for local tests.
                #[cfg(feature = "cosmos-emulator")]
                let auth = self.cosmos_key.map_or(auth, CosmosAuth::Key);
                Ok(CosmosSettings {
                    endpoint,
                    region,
                    database: self.cosmos_database,
                    container: self.cosmos_container,
                    auth,
                })
            }
            None => Err(NEEDS_DATABASE.to_owned()),
        }
    }
}

#[derive(Args)]
struct CreateUserArgs {
    /// The email the person logs in with
    email: String,
    #[command(flatten)]
    database: DatabaseArgs,
}

#[derive(Args)]
struct CreateOrgArgs {
    /// The short name used in addresses: lowercase letters, digits and hyphens
    slug: String,
    /// The name people see. Defaults to the slug
    #[arg(long)]
    name: Option<String>,
    /// The email of the account that becomes the owner
    #[arg(long)]
    owner: String,
    /// Versionless Azure Key Vault URL for org-data-kek.
    #[arg(long, env = "CK_ORG_DATA_KEK_URL")]
    org_data_kek_url: Option<String>,
    #[command(flatten)]
    database: DatabaseArgs,
}

#[derive(Args)]
struct AddMemberArgs {
    /// The slug of the organization
    slug: String,
    /// The email of the account to add
    email: String,
    /// `owner`, `admin` or `viewer`
    #[arg(long, default_value = "viewer")]
    role: String,
    #[command(flatten)]
    database: DatabaseArgs,
}

#[derive(Args)]
struct StaffArgs {
    /// The email of the account
    email: String,
    #[command(flatten)]
    database: DatabaseArgs,
}

#[derive(Args)]
struct ImportRegistryArgs {
    /// The registry file ck-forge wrote
    file: PathBuf,
    /// The slug of the organization the sticks go to
    #[arg(long)]
    org: String,
    #[command(flatten)]
    database: DatabaseArgs,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt().with_ansi(false).init();
    let cli = Cli::parse();
    let result = match cli.command {
        Some(Command::CreateUser(args)) => make_user(args).await,
        Some(Command::CreateOrg(args)) => make_org(args).await,
        Some(Command::AddMember(args)) => add_to_org(args).await,
        Some(Command::MakeStaff(args)) => set_staff(args, true).await,
        Some(Command::RevokeStaff(args)) => set_staff(args, false).await,
        Some(Command::ImportRegistry(args)) => import_registry(args).await,
        Some(Command::Ingress(args)) => run_ingress(args).await,
        Some(Command::ContestSize(args)) => run_contest_size_job(args).await,
        None => run(cli.serve).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Connects to Cosmos DB. The store owns a runtime, so it is made on a blocking thread, and must be
/// dropped on one too.
async fn connect_cosmos(settings: CosmosSettings) -> Result<CosmosStore, String> {
    tokio::task::spawn_blocking(move || {
        CosmosStore::connect(
            &settings.endpoint,
            &settings.region,
            &settings.database,
            &settings.container,
            settings.auth,
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

/// The store a one-off command works on.
async fn open_backend(settings: CosmosSettings) -> Result<Box<dyn Store>, String> {
    Ok(Box::new(connect_cosmos(settings).await?))
}

const NEEDS_DATABASE: &str =
    "the Hub needs a database: pass --cosmos-endpoint or set CK_COSMOS_ENDPOINT";

async fn make_user(args: CreateUserArgs) -> Result<(), String> {
    // Checked before the password is asked for.
    let settings = args.database.settings()?;

    // Typed at a prompt without echo, twice. It is never read from an argument or the environment,
    // so it does not end up in a shell history or a process list.
    let password = rpassword::prompt_password(format!(
        "Password for {} (at least {MIN_PASSWORD_LENGTH} characters): ",
        args.email
    ))
    .map_err(|e| e.to_string())?;
    let again = rpassword::prompt_password("Password again: ").map_err(|e| e.to_string())?;
    if password != again {
        return Err("the two passwords are not the same".to_owned());
    }

    let store = open_backend(settings).await?;
    let email = args.email.clone();
    let result = tokio::task::spawn_blocking(move || {
        let result = create_user(
            store.as_ref(),
            PasswordCost::default(),
            OffsetDateTime::now_utc(),
            &email,
            &password,
        );
        // The store is dropped on this blocking thread too, where closing the connection is safe.
        drop(store);
        result
    })
    .await
    .map_err(|e| e.to_string())?;
    match result {
        Ok(_) => {
            // Said as a log line, like everything else this program says.
            tracing::info!(email = %args.email, "the account was made");
            Ok(())
        }
        Err(CreateUserError::BadEmail) => Err("that is not an email address".to_owned()),
        Err(CreateUserError::PasswordTooShort) => Err(format!(
            "the password must have at least {MIN_PASSWORD_LENGTH} characters"
        )),
        Err(CreateUserError::EmailTaken) => {
            Err("an account with that email already exists".to_owned())
        }
        Err(CreateUserError::Unavailable) => Err("the database could not be written".to_owned()),
    }
}

/// Runs `work` against the database on a thread where blocking is fine.
async fn with_store<T: Send + 'static>(
    database: DatabaseArgs,
    work: impl FnOnce(&dyn Store) -> T + Send + 'static,
) -> Result<T, String> {
    let store = open_backend(database.settings()?).await?;
    tokio::task::spawn_blocking(move || {
        let result = work(store.as_ref());
        // Dropped on this blocking thread, where closing the connection is safe.
        drop(store);
        result
    })
    .await
    .map_err(|e| e.to_string())
}

fn organization_problem(error: &OrganizationError) -> String {
    match error {
        OrganizationError::BadSlug => "the slug must be lowercase letters, digits and hyphens \
             (not at the ends), at most 63 characters, and the name must not be empty"
            .to_owned(),
        OrganizationError::SlugTaken => "an organization with that slug exists".to_owned(),
        OrganizationError::NoSuchOrganization => {
            "there is no organization with that slug".to_owned()
        }
        OrganizationError::NoSuchUser => "there is no account with that email".to_owned(),
        OrganizationError::AlreadyMember => "that account is already a member".to_owned(),
        OrganizationError::Unavailable => "the database could not be written".to_owned(),
    }
}

async fn make_org(args: CreateOrgArgs) -> Result<(), String> {
    let name = args.name.unwrap_or_else(|| args.slug.clone());
    let (slug, owner) = (args.slug, args.owner);
    let client_id = args.database.cosmos_client_id.clone();
    let store = open_backend(args.database.settings()?).await?;
    let made = {
        let (slug, owner) = (slug.clone(), owner.clone());
        tokio::task::spawn_blocking(move || {
            let mut hub = Hub::new(
                Registry::empty(),
                store.into(),
                None,
                Box::new(OffsetDateTime::now_utc),
            );
            if let Some(url) = args.org_data_kek_url {
                hub = hub.with_org_data_kek(&url, client_id)?;
            }
            Ok::<_, String>(hub.create_organization(&slug, &name, &owner))
        })
        .await
        .map_err(|error| error.to_string())??
    };
    match made {
        Ok(_) => {
            tracing::info!(slug = %slug, owner = %owner, "the organization was made");
            Ok(())
        }
        Err(error) => Err(organization_problem(&error)),
    }
}

async fn add_to_org(args: AddMemberArgs) -> Result<(), String> {
    let role = Role::parse(&args.role).ok_or("the role must be owner, admin or viewer")?;
    let (slug, email) = (args.slug, args.email);
    let added = {
        let (slug, email) = (slug.clone(), email.clone());
        with_store(args.database, move |store| {
            add_member(store, &slug, &email, role)
        })
        .await?
    };
    match added {
        Ok(()) => {
            tracing::info!(slug = %slug, email = %email, role = %args.role, "the member was added");
            Ok(())
        }
        Err(error) => Err(organization_problem(&error)),
    }
}

async fn set_staff(args: StaffArgs, staff: bool) -> Result<(), String> {
    let email = args.email;
    let changed = {
        let email = email.clone();
        with_store(args.database, move |store| {
            let user = store.user_by_email(&email)?;
            if let Some(user) = &user {
                store.set_staff(&user.id, staff)?;
            }
            Ok::<bool, StoreError>(user.is_some())
        })
        .await?
    };
    match changed {
        Ok(true) => {
            tracing::info!(email = %email, staff, "the staff flag was set");
            Ok(())
        }
        Ok(false) => Err("there is no account with that email".to_owned()),
        Err(_) => Err("the database could not be written".to_owned()),
    }
}

/// The part of a registry file the Hub needs.
#[derive(serde::Deserialize)]
struct File {
    sticks: Vec<NewStick>,
}

async fn import_registry(args: ImportRegistryArgs) -> Result<(), String> {
    let text = tokio::fs::read_to_string(&args.file)
        .await
        .map_err(|e| format!("cannot read {}: {e}", args.file.display()))?;
    let file: File = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not a registry file: {e}", args.file.display()))?;

    let store = open_backend(args.database.settings()?).await?;
    let slug = args.org;
    let result = tokio::task::spawn_blocking(move || {
        let result = match store.organization_by_slug(&slug) {
            Ok(Some(organization)) => Ok(register_sticks(
                store.as_ref(),
                &organization.id,
                &|_| None,
                file.sticks,
            )),
            Ok(None) => Err("there is no organization with that slug".to_owned()),
            Err(error) => Err(error.to_string()),
        };
        drop(store);
        result
    })
    .await
    .map_err(|e| e.to_string())??;
    match result {
        Ok(done) => {
            tracing::info!(
                added = done.added,
                already_known = done.already_known,
                "the registry was imported"
            );
            if done.conflicts.is_empty() {
                Ok(())
            } else {
                Err(format!(
                    "these sticks are already registered with a different secret and were left as they are: {}",
                    done.conflicts.join(", ")
                ))
            }
        }
        Err(RegisterError::Invalid(why)) => Err(why),
        Err(RegisterError::Unavailable) => Err("the database could not be written".to_owned()),
    }
}

/// The reply address of the flag. Anything that could add a mail header or markup is refused.
fn reply_to(address: &str) -> Result<Option<String>, String> {
    if address.is_empty() {
        return Ok(None);
    }
    let plain = address
        .chars()
        .all(|c| c.is_ascii_graphic() && !"<>()[],;:#?%&\\\"".contains(c));
    if !plain || address.matches('@').count() != 1 {
        return Err("--mail-reply-to (or CK_MAIL_REPLY_TO) is not an email address".to_owned());
    }
    Ok(Some(address.to_owned()))
}

/// A mailer and the address its links start with.
type MailSetup = (Arc<dyn Mailer>, String);

/// The mailer the flags ask for, with the address its links start with. The Azure key is read from the
/// environment only, never from a flag, so it is not in a process list.
fn mailer_from(args: &ServeArgs) -> Result<Option<MailSetup>, String> {
    let (Some(kind), Some(url)) = (&args.mail, &args.public_url) else {
        return Ok(None);
    };
    // Real mail goes to other people, so its links must not travel in the clear.
    let url = link_base(url, matches!(kind, MailKind::Acs))
        .map_err(|e| format!("--public-url (or CK_PUBLIC_URL): {e}"))?;
    let mailer: Arc<dyn Mailer> = match kind {
        MailKind::Console => {
            tracing::warn!("mail goes to the console: do not use this on a shared Hub");
            Arc::new(ConsoleMailer)
        }
        MailKind::Acs => {
            let endpoint = args
                .mail_endpoint
                .as_deref()
                .ok_or("--mail acs needs --mail-endpoint (or CK_MAIL_ENDPOINT)")?;
            let sender = args
                .mail_from
                .as_deref()
                .ok_or("--mail acs needs --mail-from (or CK_MAIL_FROM)")?;
            let key = std::env::var("CK_ACS_KEY")
                .map_err(|_| "--mail acs needs the key in the environment variable CK_ACS_KEY")?;
            Arc::new(AcsMailer::new(endpoint, sender, &key).map_err(|e| e.to_string())?)
        }
    };
    Ok(Some((mailer, url)))
}

#[allow(clippy::too_many_lines)] // the start-up steps in order read best in one place
async fn run(args: ServeArgs) -> Result<(), String> {
    // Checked first, so wrong mail settings stop the program before it connects to anything.
    let mailer = mailer_from(&args)?;
    // An empty variable means not set, as deployment templates often pass one.
    let legal_url = args
        .legal_url
        .as_deref()
        .filter(|url| !url.is_empty())
        .map(|url| link_base(url, true).map_err(|e| format!("--legal-url (or CK_LEGAL_URL): {e}")))
        .transpose()?;
    if mailer.is_some() && legal_url.is_none() {
        tracing::warn!(
            "the page and mail have no links to a privacy notice and terms: set CK_LEGAL_URL"
        );
    }
    let reply_to = reply_to(&args.mail_reply_to)?;
    let org_data_kek_client_id = args.database.cosmos_client_id.clone();
    // A missing database is reported before any file is opened.
    let settings = args.database.settings()?;
    // Sticks come from the database, from this file, or from both. A Hub that has neither knows no
    // stick, and every heartbeat is refused.
    let registry = match &args.registry {
        Some(path) => Registry::open(path).map_err(|e| e.to_string())?,
        None => Registry::empty(),
    };
    let log = match &args.log {
        Some(path) => Some(
            tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .await
                .map_err(|e| format!("cannot open the log {}: {e}", path.display()))?
                .into_std()
                .await,
        ),
        None => None,
    };
    // Cosmos DB has no schema to migrate and no row security: organizations are kept apart by the
    // partition key, and the store keeps its own small runtime.
    let (store, metrics): (Arc<dyn Store>, _) = {
        let store = Arc::new(connect_cosmos(settings).await?);
        let metrics = store.metrics();
        // The store owns a runtime, which panics when it is dropped inside an async task, and
        // the Hub's tasks and threads may hold the last reference at shutdown. This reference
        // is never given back: the process is ending, and the operating system frees it.
        Box::leak(Box::new(Arc::clone(&store)));
        (store, metrics)
    };
    let watchers = round_watchers(&store, &args.codeforces);
    start_contest_watchers(&watchers, &store, &args.codeforces, &args.vjudge).await?;
    let mut hub = Hub::new(registry, store, log, Box::new(OffsetDateTime::now_utc))
        .with_metrics(metrics)
        .with_watchers(watchers)
        .with_view_cache();
    if let Some(account) = &args.download.download_account {
        let (download, recordings) = storage_containers(&args.download, account)?;
        hub = hub
            .with_images(Arc::new(StorageImages::new(download.clone())))
            .with_curated_docs(Arc::new(AzureBlobs::new(download.clone())))
            .with_download(download)
            .with_recordings(
                Arc::new(AzureBlobs::new(recordings)),
                args.download.recording_retention_days,
            );
    }
    if let Some((mailer, url)) = mailer {
        hub = hub.with_mail(mailer, &url);
    }
    if let Some(url) = legal_url {
        hub = hub.with_legal_url(&url);
    }
    hub = hub.with_support(reply_to);
    if let Some(key) = settings_signing_key(args.config_signing_key.as_deref())? {
        hub = hub.with_config_signing_key(key);
    }
    hub = hub.with_refused_untagged_signatures(args.refuse_untagged_signatures);
    if let Some(url) = args.org_data_kek_url {
        hub = hub.with_org_data_kek(&url, org_data_kek_client_id)?;
    } else {
        // Without it no stick can open a session, and their heartbeats are refused with no other hint.
        tracing::warn!(
            "CK_ORG_DATA_KEK_URL is not set: sticks that announce a session are refused"
        );
    }
    let secret_key = args
        .secret_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty());
    if let Some(text) = secret_key {
        hub = hub.with_secret_key(ck_hub::SecretBox::from_base64(text)?);
        tracing::info!("profile Wi-Fi passwords are kept encrypted");
    } else {
        tracing::info!("no CK_SECRET_KEY: profile Wi-Fi passwords are not kept");
    }
    // Public contests need no key, so this is always possible; the key and secret are not used.
    hub = hub.with_judge(Arc::new(CodeforcesClient::new(
        "https://codeforces.com",
        None,
    )));
    hub = hub.with_vjudge(Arc::new(VjudgeClient::new("https://vjudge.net")));
    if let Some(token) = args.contest_mode_token.filter(|token| !token.is_empty()) {
        hub = hub.with_contest_mode_token(token);
    }
    if let Some(secret) = args.ingress_secret.filter(|secret| !secret.is_empty()) {
        hub = hub.with_ingress_secret(secret);
    } else {
        // Without it every stick looks like it is on the proxy's network, so the network flag never fires.
        tracing::warn!("no ingress secret is set: the network-change flag needs it");
    }
    let inbox = args
        .queue_url
        .as_deref()
        .filter(|url| !url.is_empty())
        .map(|queue| configured_inbox(queue, args.download.storage_client_id.clone()))
        .transpose()?;
    if let Some(inbox) = &inbox {
        hub = hub.with_inbox(Arc::clone(inbox), args.queue_resource_id.as_deref());
    }
    let hub = Arc::new(hub);
    start_recording_purge(&hub);
    start_archive_purge(&hub);
    start_every_ten_seconds(
        &hub,
        "refusal-flush",
        "the refusal counts were not all written",
        Hub::flush_refusals,
    );
    start_every_ten_seconds(
        &hub,
        "history-save",
        "the stick histories were not all saved",
        Hub::save_folds,
    );
    // Opens and closes the `offline` alerts of sticks inside their contest window.
    start_every_ten_seconds(
        &hub,
        "silence-watch",
        "the offline alerts were not checked",
        Hub::check_silence,
    );
    start_following(&hub);
    if let Some(inbox) = inbox {
        start_dead_letter_purge(&inbox);
        inbox
            .start(Arc::clone(&hub))
            .map_err(|error| format!("the queue cannot be read: {error}"))?;
    }

    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .map_err(|e| format!("cannot listen on {}: {e}", args.listen))?;
    tracing::info!("ck-hub {VERSION} listening on {}", args.listen);
    axum::serve(
        listener,
        router(hub).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .map_err(|e| e.to_string())
}

/// The key stick settings are signed with, read from the environment. Only the id of its public
/// half is logged, never the key. A blank value means the Hub does not sign.
fn settings_signing_key(text: Option<&str>) -> Result<Option<ConfigSigningKey>, String> {
    let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
        tracing::info!("no CK_CONFIG_SIGNING_KEY: stick settings cannot be signed");
        return Ok(None);
    };
    let key = ConfigSigningKey::from_seed_base64(text)
        .map_err(|_| "CK_CONFIG_SIGNING_KEY is not a settings signing key".to_owned())?;
    tracing::info!(key = %key.verifying_key().key_id(), "stick settings signing is on");
    Ok(Some(key))
}

/// One run of the contest-size job. The database is only read, and the judges are public.
async fn run_contest_size_job(args: ContestSizeArgs) -> Result<(), String> {
    let up = Size::parse(&args.up_cpu, &args.up_memory, args.up_min_replicas)?;
    let down = Size::parse(&args.down_cpu, &args.down_memory, args.down_min_replicas)?;
    if !args.hub_app_id.starts_with("/subscriptions/") {
        return Err("CK_HUB_APP_ID must be an Azure resource id".to_owned());
    }
    let client_id = args.database.cosmos_client_id.clone();
    let store: Arc<dyn Store> = Arc::new(connect_cosmos(args.database.settings()?).await?);
    // The store owns a runtime, which must be dropped on a blocking thread: the hub goes there.
    tokio::task::spawn_blocking(move || {
        let hub = Hub::new(
            Registry::empty(),
            store,
            None,
            Box::new(OffsetDateTime::now_utc),
        )
        .with_judge(Arc::new(CodeforcesClient::new(
            "https://codeforces.com",
            None,
        )))
        .with_vjudge(Arc::new(VjudgeClient::new("https://vjudge.net")));
        run_contest_size(
            &hub,
            &ContestSizeSettings {
                app_id: args.hub_app_id,
                client_id,
                lead: time::Duration::minutes(args.lead_minutes),
                grace: time::Duration::minutes(args.grace_minutes),
                up,
                down,
            },
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Runs the proxy until it is told to stop, then keeps the status history.
async fn run_ingress(args: IngressArgs) -> Result<(), String> {
    // The identity's token and the shared secret go with the requests.
    for (name, address) in [
        ("CK_QUEUE_URL", Some(&args.queue_url)),
        ("CK_STATUS_URL", args.status_url.as_ref()),
    ] {
        if address.is_some_and(|address| !address.starts_with("https://")) {
            return Err(format!("{name} must be an https address"));
        }
    }
    if !args.hub_url.starts_with("https://") {
        return Err("CK_HUB_URL must be an https address".to_owned());
    }
    let (Ok(identity), Ok(header)) = (
        std::env::var("IDENTITY_ENDPOINT"),
        std::env::var("IDENTITY_HEADER"),
    ) else {
        return Err("the proxy needs a managed identity (IDENTITY_ENDPOINT)".to_owned());
    };
    let queue = Inbox::new(&args.queue_url, identity, header, args.client_id);
    let starting = tokio::task::spawn_blocking(move || {
        Ingress::start(&args.hub_url, queue, args.ingress_secret, args.status_url)
    });
    let ingress = starting.await.map_err(|e| e.to_string())?;
    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .map_err(|e| format!("cannot listen on {}: {e}", args.listen))?;
    tracing::info!("passing requests on from {}", args.listen);
    axum::serve(
        listener,
        ingress_router(Arc::clone(&ingress)).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || ingress.save_status())
        .await
        .map_err(|e| e.to_string())
}

fn configured_inbox(queue: &str, client_id: Option<String>) -> Result<Arc<Inbox>, String> {
    // The identity's token goes with every request.
    if !queue.starts_with("https://") {
        return Err("CK_QUEUE_URL must be an https address".to_owned());
    }
    let (Ok(identity), Ok(header)) = (
        std::env::var("IDENTITY_ENDPOINT"),
        std::env::var("IDENTITY_HEADER"),
    ) else {
        return Err("CK_QUEUE_URL needs a managed identity (IDENTITY_ENDPOINT)".to_owned());
    };
    Ok(Arc::new(Inbox::new(queue, identity, header, client_id)))
}

/// Asks the judges about the people sticks saw submit, one at a time, because Codeforces allows
/// about one call every two seconds.
fn start_following(hub: &Arc<Hub>) {
    let hub = Arc::clone(hub);
    let started = std::thread::Builder::new()
        .name("follow".into())
        .spawn(move || {
            let mut wait = Duration::from_secs(2);
            // Until it works, nobody who submitted before the start is followed.
            let mut restored = false;
            loop {
                if !restored {
                    match hub.follow_recent() {
                        Ok(()) => restored = true,
                        Err(error) => tracing::error!("the recent submits cannot be read: {error}"),
                    }
                }
                wait = match hub.check_next_followed() {
                    Ok(_) => Duration::from_secs(2),
                    Err(error) => {
                        tracing::warn!("a judge could not be checked: {error}");
                        (wait * 2).min(Duration::from_secs(60))
                    }
                };
                std::thread::sleep(wait);
            }
        });
    if let Err(error) = started {
        tracing::error!("the judge checks cannot start: {error}");
    }
}

/// Removes expired recordings every hour, on a thread of its own because the store and the storage
/// calls block.
fn start_recording_purge(hub: &Arc<Hub>) {
    let hub = Arc::clone(hub);
    let started = std::thread::Builder::new()
        .name("recording-purge".into())
        .spawn(move || {
            loop {
                match hub.purge_recordings() {
                    Ok(0) => {}
                    Ok(removed) => tracing::info!("removed {removed} expired recordings"),
                    Err(error) => tracing::error!("{error}"),
                }
                std::thread::sleep(Duration::from_secs(3600));
            }
        });
    if let Err(error) = started {
        tracing::error!("the recording clean-up cannot start: {error}");
    }
}

/// Runs `job` every 10 seconds on a thread of its own, because the store blocks. A failure is
/// logged as `what` and the next round tries again.
fn start_every_ten_seconds(
    hub: &Arc<Hub>,
    name: &str,
    what: &'static str,
    job: fn(&Hub) -> Result<(), StoreError>,
) {
    let hub = Arc::clone(hub);
    let started = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(10));
                if let Err(error) = job(&hub) {
                    tracing::warn!("{what}: {error}");
                }
            }
        });
    if let Err(error) = started {
        tracing::error!("{name} cannot start: {error}");
    }
}

/// The wait before the first clean-up: 2 to 5 minutes from `random`, so it does not land on the start-up
/// and the sticks' catch-up after a restart or deploy.
fn first_cleanup_delay(random: u64) -> Duration {
    Duration::from_secs(120 + random % 181)
}

/// The pause between two sticks or organizations in the clean-up: 500 sticks add 125 s to an hour.
const CLEANUP_PAUSE: Duration = Duration::from_millis(250);

/// Deletes archived sticks whose time is up and other expired data, every hour, on a thread of its own.
fn start_archive_purge(hub: &Arc<Hub>) {
    let hub = Arc::clone(hub);
    ck_hub::set_cleanup_pause(CLEANUP_PAUSE);
    let started = std::thread::Builder::new()
        .name("archive-purge".into())
        .spawn(move || {
            let mut random = [0_u8; 8];
            // Without random bytes the wait is the shortest one.
            let _ = getrandom::fill(&mut random);
            std::thread::sleep(first_cleanup_delay(u64::from_le_bytes(random)));
            loop {
                if let Err(error) = hub.purge_activity() {
                    tracing::error!("{error}");
                }
                if let Err(error) = hub.purge_expired() {
                    tracing::error!("{error}");
                }
                match hub.purge_archived_sticks() {
                    Ok(0) => {}
                    Ok(removed) => tracing::info!("deleted {removed} archived sticks"),
                    Err(error) => tracing::error!("{error}"),
                }
                match hub.run_retention() {
                    Ok(0) => {}
                    Ok(removed) => tracing::info!("retention deleted {removed} documents"),
                    Err(error) => tracing::error!("{error}"),
                }
                std::thread::sleep(Duration::from_secs(3600));
            }
        });
    if let Err(error) = started {
        tracing::error!("the archived stick clean-up cannot start: {error}");
    }
}

/// How long a dead-lettered message may stay, from when its stick sent it. The queue holds a message
/// 14 days before setting it aside, so this leaves about two weeks to look at the alert.
const DEAD_LETTER_DAYS: i64 = 30;

/// Deletes dead-lettered queue messages past [`DEAD_LETTER_DAYS`], every hour, on a thread of its own.
fn start_dead_letter_purge(inbox: &Arc<Inbox>) {
    let inbox = Arc::clone(inbox);
    let started = std::thread::Builder::new()
        .name("dead-letter-purge".into())
        .spawn(move || {
            loop {
                let cutoff = OffsetDateTime::now_utc() - time::Duration::days(DEAD_LETTER_DAYS);
                if let Err(error) = inbox.purge_dead_letters(cutoff) {
                    tracing::error!("the dead-letter queue was not purged: {error}");
                }
                std::thread::sleep(Duration::from_secs(3600));
            }
        });
    if let Err(error) = started {
        tracing::error!("the dead-letter purge cannot start: {error}");
    }
}

/// The watchers of the contests' rounds. Public contests need no key; a configured key and secret
/// are used for gyms and group contests.
fn round_watchers(store: &Arc<dyn Store>, codeforces: &CodeforcesArgs) -> Arc<Watchers> {
    let credentials = codeforces
        .codeforces_key
        .clone()
        .zip(codeforces.codeforces_secret.clone());
    Arc::new(Watchers::new(
        Arc::clone(store),
        Box::new(move |kind| match kind {
            JudgeKind::Codeforces => Box::new(CodeforcesClient::new(
                "https://codeforces.com",
                credentials.clone(),
            )),
            JudgeKind::Vjudge => Box::new(VjudgeClient::new("https://vjudge.net").paced()),
        }),
    ))
}

/// Follows the Codeforces and `VJudge` rounds the Hub was told about by flag, and those of the
/// stored contests. A round both name gets one poller.
async fn start_contest_watchers(
    watchers: &Arc<Watchers>,
    store: &Arc<dyn Store>,
    codeforces: &CodeforcesArgs,
    vjudge: &VjudgeArgs,
) -> Result<(), String> {
    let store = Arc::clone(store);
    let watchers = Arc::clone(watchers);
    let flags = [
        (
            JudgeKind::Codeforces,
            codeforces.codeforces_contest,
            &codeforces.codeforces_organization,
        ),
        (
            JudgeKind::Vjudge,
            vjudge.vjudge_contest,
            &vjudge.vjudge_organization,
        ),
    ]
    .map(|(kind, round, slug)| (kind, round, slug.clone()));
    tokio::task::spawn_blocking(move || {
        for (kind, round, slug) in flags {
            let (Some(round), Some(slug)) = (round, slug) else {
                continue;
            };
            let organization = store
                .organization_by_slug(&slug)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| {
                    format!("no organization {slug} for the {} contest", kind.label())
                })?;
            watchers.follow(&organization.id, kind, round, true);
        }
        watchers.sync_all().map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Resolves on Ctrl-C, or on SIGTERM, which is what `docker stop` sends.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! { () = ctrl_c => {}, _ = term.recv() => {} }
            }
            Err(_) => ctrl_c.await,
        }
    }
    #[cfg(not(unix))]
    ctrl_c.await;
}

/// The downloads and recordings containers, signed with the account key or the managed identity.
fn storage_containers(args: &DownloadArgs, account: &str) -> Result<(Download, Download), String> {
    let delegation = if args.download_key.is_some() {
        None
    } else {
        let delegation = Delegation::from_environment(account, args.storage_client_id.clone())
            .ok_or("set CK_DOWNLOAD_KEY, or run with a managed identity (IDENTITY_ENDPOINT)")?;
        delegation.start();
        Some(delegation)
    };
    tracing::info!(
        "storage links are signed with {}",
        if delegation.is_some() {
            "the managed identity"
        } else {
            "the account key"
        }
    );
    let make = |container: &str| match (&args.download_key, &delegation) {
        (Some(key), _) => Download::new(account, container, key),
        (None, Some(delegation)) => {
            Download::with_delegation(account, container, Arc::clone(delegation))
        }
        (None, None) => Err(ck_hub::DownloadError::NoKey),
    };
    let downloads = make(&args.download_container).map_err(|e| e.to_string())?;
    let recordings = make(&args.recordings_container).map_err(|e| e.to_string())?;
    // A wrong signature or a missing role shows in the log at start, not at the first download.
    let checked = [downloads.clone(), recordings.clone()];
    std::thread::spawn(move || {
        for container in checked {
            match container.self_test(OffsetDateTime::now_utc()) {
                Ok(text) => tracing::info!("storage self-test: {text}"),
                Err(reason) => tracing::error!("storage self-test failed: {reason}"),
            }
        }
    });
    Ok((downloads, recordings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_cleanup_waits_two_to_five_minutes() {
        for random in [0, 180, 181, 12345, u64::MAX] {
            let delay = first_cleanup_delay(random);
            assert!(delay >= Duration::from_secs(120) && delay <= Duration::from_secs(300));
        }
        assert_eq!(first_cleanup_delay(0), Duration::from_secs(120));
        assert_eq!(first_cleanup_delay(180), Duration::from_secs(300));
        assert_eq!(first_cleanup_delay(181), Duration::from_secs(120));
    }

    fn settings(endpoint: Option<&str>, region: Option<&str>) -> DatabaseArgs {
        DatabaseArgs {
            cosmos_endpoint: endpoint.map(str::to_owned),
            cosmos_region: region.map(str::to_owned),
            cosmos_database: "ckhub".to_owned(),
            cosmos_container: "hub".to_owned(),
            cosmos_client_id: None,
            #[cfg(feature = "cosmos-emulator")]
            cosmos_key: None,
        }
    }

    #[test]
    fn no_database_setting_is_refused() {
        for region in [None, Some("West Europe")] {
            let error = settings(None, region).settings().err().unwrap_or_default();
            assert!(error.contains("CK_COSMOS_ENDPOINT"), "{error}");
        }
    }

    #[test]
    fn cosmos_needs_its_region() {
        for region in [None, Some(" ")] {
            let error = settings(Some("https://c"), region)
                .settings()
                .err()
                .unwrap_or_default();
            assert!(error.contains("CK_COSMOS_REGION"), "{error}");
        }
    }

    #[test]
    fn the_endpoint_and_region_choose_cosmos() {
        let Ok(chosen) = settings(Some("https://c"), Some("West Europe")).settings() else {
            panic!("Cosmos DB was not chosen");
        };
        assert_eq!(chosen.region, "West Europe");
        assert_eq!(
            (chosen.database.as_str(), chosen.container.as_str()),
            ("ckhub", "hub")
        );
        assert!(matches!(chosen.auth, CosmosAuth::DeveloperTools));

        let mut with_identity = settings(Some("https://c"), Some("West Europe"));
        with_identity.cosmos_client_id = Some("id".to_owned());
        let Ok(chosen) = with_identity.settings() else {
            panic!("Cosmos DB was not chosen");
        };
        assert!(matches!(
            chosen.auth,
            CosmosAuth::ManagedIdentity { client_id: Some(_) }
        ));
    }
}
