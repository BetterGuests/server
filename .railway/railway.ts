import { defineRailway, github, preserve, project, service } from "railway/iac";

export const partial = "betterguests-server";

const source = github("BetterGuests/server", { branch: "main" });

const preserved = <Name extends string>(...names: Name[]) =>
  Object.fromEntries(names.map((name) => [name, preserve()])) as Record<Name, ReturnType<typeof preserve>>;

export default defineRailway(() => {
  const api = service("Server | betterguests", {
    source,
    build: "cargo build --release --locked --bin betterguests && cp target/release/betterguests server",
    start: "./server",
    healthcheck: "/ready",
    healthcheckTimeout: 120,
    deploy: { restartPolicyType: "ALWAYS", drainingSeconds: 15 },
    replicas: { "us-east4-eqdc4a": 1 },
    domains: [{ domain: "api.better-guests.com", port: 8080 }],
    env: preserved(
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
    replicas: { sfo: 1 },
    env: preserved(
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
    env: preserved("DB_EXPECTED_MIGRATOR_ROLE", "DB_EXPECTED_ROLE", "MIGRATION_DATABASE_URL"),
  });

  return project("Real Talk | Better Guests", {
    resources: [api, identity, migrations],
  });
});
