import { bucket, defineRailway, github, postgres, preserve, project, ref, service } from "railway/iac";

export const partial = "betterguests-server";

const preserved = <Name extends string>(...names: Name[]) =>
  Object.fromEntries(names.map((name) => [name, preserve()])) as Record<Name, ReturnType<typeof preserve>>;

const localWeb = "http://localhost:5177";
const localWebOrigins = ["http://localhost:5173", localWeb];

export default defineRailway((ctx) => {
  const staging = ctx.isEnvironment("staging");
  const source = github("BetterGuests/server", { branch: staging ? "rust-server" : "main" });
  const database = staging ? postgres("Postgres | staging", { region: "us-east4-eqdc4a" }) : undefined;
  const files = staging ? bucket("staging-files", { region: "iad" }) : undefined;
  const documents = staging ? bucket("staging-id-documents", { region: "iad" }) : undefined;

  const storage = (prefix: string, store: ReturnType<typeof bucket>) => ({
    [`${prefix}S3_ENDPOINT`]: ref(store, "ENDPOINT"),
    [`${prefix}S3_BUCKET`]: ref(store, "BUCKET"),
    [`${prefix}S3_REGION`]: ref(store, "REGION"),
    [`${prefix}S3_ACCESS_KEY_ID`]: ref(store, "ACCESS_KEY_ID"),
    [`${prefix}S3_SECRET_ACCESS_KEY`]: ref(store, "SECRET_ACCESS_KEY"),
    [`${prefix}S3_URL_STYLE`]: "virtual-host",
  });

  const api = service("Server | betterguests", {
    source,
    build: "cargo build --release --locked --bin betterguests && cp target/release/betterguests server",
    start: "./server",
    healthcheck: "/ready",
    healthcheckTimeout: 120,
    deploy: { restartPolicyType: "ALWAYS", drainingSeconds: 15 },
    replicas: { "us-east4-eqdc4a": 1 },
    domains: staging ? [] : [{ domain: "api.better-guests.com", port: 8080 }],
    env: staging && files
      ? {
          ...preserved(
            "AGENT_CONFIRM_SECRET",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_WORKSPACE_ID",
            "CLERK_SECRET_KEY",
            "DATABASE_URL",
            "EMAIL_FROM",
            "GEOAPIFY_API_KEY",
            "IDENTITY_SERVICE_SECRET",
            "RESEND_API_KEY",
            "SMART_SEARCH_ENABLED",
            "STRIPE_SECRET_KEY",
            "TEST_SKIP_ACCOUNTS",
          ),
          ...storage("", files),
          ALLOWED_ORIGINS: JSON.stringify(localWebOrigins),
          API_PUBLIC_URL: "https://${{RAILWAY_PUBLIC_DOMAIN}}",
          APP_WEB_URL: localWeb,
          DB_EXPECTED_MIGRATOR_ROLE: "betterguests_migrator",
          DB_EXPECTED_ROLE: "betterguests_app",
          IDENTITY_SERVICE_URL: "http://${{identity-verification.RAILWAY_PRIVATE_DOMAIN}}:8080",
          PORT: "8080",
          SENTRY_ENVIRONMENT: "staging",
          TEST_TIME_SKIP: "true",
        }
      : preserved(
      "AGENT_CONFIRM_SECRET",
      "ALLOWED_ORIGINS",
      "ANTHROPIC_API_KEY",
      "ANTHROPIC_WORKSPACE_ID",
      "API_PUBLIC_URL",
      "APP_WEB_URL",
      "BASE_URL",
      "CLERK_SECRET_KEY",
      "DATABASE_URL",
      "DB_APPLICATION_NAME",
      "DB_EXPECTED_MIGRATOR_ROLE",
      "DB_EXPECTED_ROLE",
      "DB_MAX_CONNS",
      "DB_MIN_IDLE_CONNS",
      "EMAIL_FROM",
      "GEOAPIFY_API_KEY",
      "IDENTITY_SERVICE_SECRET",
      "IDENTITY_SERVICE_URL",
      "PAYOUTS_WEB_URL",
      "PORT",
      "RESEND_API_KEY",
      "S3_ACCESS_KEY_ID",
      "S3_BUCKET",
      "S3_ENDPOINT",
      "S3_REGION",
      "S3_SECRET_ACCESS_KEY",
      "SENTRY_DSN",
      "SENTRY_ENVIRONMENT",
      "SETTLEMENT_ENABLED",
      "SETTLEMENT_STARTS_ON",
      "SMART_SEARCH_ENABLED",
      "STRIPE_SECRET_KEY",
      "STRIPE_WEBHOOK_SECRET",
    ),
  });

  const identity = service("identity-verification", {
    source,
    build: "cargo run --locked --bin facemodels && cargo build --release --locked --features facemodels --bin identity && cp target/release/identity identity",
    start: "./identity",
    healthcheck: "/ready",
    healthcheckTimeout: 120,
    deploy: { restartPolicyType: "ALWAYS", drainingSeconds: 30 },
    replicas: staging ? { "us-east4-eqdc4a": 1 } : { sfo: 1 },
    env: staging && documents
      ? {
          ...preserved("DATABASE_URL", "IDENTITY_SERVICE_SECRET"),
          ...storage("IDENTITY_", documents),
          DB_EXPECTED_ROLE: "betterguests_app",
          PORT: "8080",
        }
      : preserved(
      "DATABASE_URL",
      "DB_APPLICATION_NAME",
      "DB_EXPECTED_ROLE",
      "IDENTITY_FACE_MATCH",
      "IDENTITY_FACE_MATCH_STATES",
      "IDENTITY_S3_ACCESS_KEY_ID",
      "IDENTITY_S3_BUCKET",
      "IDENTITY_S3_ENDPOINT",
      "IDENTITY_S3_REGION",
      "IDENTITY_S3_SECRET_ACCESS_KEY",
      "IDENTITY_S3_URL_STYLE",
      "IDENTITY_SERVICE_SECRET",
      "PORT",
      "RAILPACK_BUILD_CMD",
      "RAILPACK_START_CMD",
    ),
  });

  const migrations = service("Migrations | betterguests", {
    source,
    build: "cargo build --release --locked --bin migrate && cp target/release/migrate migrate",
    start: "./migrate up",
    deploy: { restartPolicyType: "NEVER" },
    replicas: { "us-east4-eqdc4a": 1 },
    env: staging
      ? {
          ...preserved("MIGRATION_DATABASE_URL"),
          DB_EXPECTED_MIGRATOR_ROLE: "betterguests_migrator",
          DB_EXPECTED_ROLE: "betterguests_app",
        }
      : preserved("DB_EXPECTED_MIGRATOR_ROLE", "DB_EXPECTED_ROLE", "MIGRATION_DATABASE_URL"),
  });

  return project("Real Talk | Better Guests", {
    resources: [api, identity, migrations, ...[database, files, documents].filter((resource) => resource !== undefined)],
  });
});
