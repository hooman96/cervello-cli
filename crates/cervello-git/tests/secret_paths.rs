use cervello_git::is_secret_path;

#[test]
fn secret_paths_are_recognized() {
    for p in [
        ".env",
        "app/.env.prod",
        "certs/server.pem",
        "deploy/prod.tfvars",
        "infra/terraform.tfstate",
        "infra/terraform.tfstate.backup",
        ".git-credentials",
        "web/.htpasswd",
        "gcp/my-service-account.json",
        "gcp/service_account_prod.json",
        "kubeconfig",
        "ops/kubeconfig.yaml",
        "helm/secrets.yaml",
        "helm/Secrets.yml",
        "home/.ssh/config",
        "config/secrets/token.txt",
        ".netrc",
        "id_ed25519.pub",
    ] {
        assert!(is_secret_path(p), "{p} should be secret");
    }
    for p in ["app.py", "docs/service-account.md", "terraform/main.tf", "k8s/deployment.yaml", "secrets_test.py"] {
        assert!(!is_secret_path(p), "{p} should not be secret");
    }
}
