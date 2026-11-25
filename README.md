<p align="center">
  <img src="assets/pesto-logo.png" alt="Pesto" width="720">
</p>

# Pesto

A free, open-source desktop app for working with your Kubernetes clusters.

Pesto reads the clusters you already have in your kubeconfig and puts them in one place. No account, no subscription, nothing to sign up for. It uses the same access you already have, so you can only see and do what your cluster permissions allow.

## What you can do

- **Switch clusters in one click** from the menu under the logo.
- **Browse everything**: pods, deployments, nodes, secrets, Helm releases and more, with search, namespace filters and sortable columns. Resources in the same namespace share a soft background colour so they are easy to tell apart.
- **Look inside**: read logs live, open a shell in a pod or node, and view or edit YAML with a preview of the change before you apply it.
- **Operate safely**: scale, restart, delete and port-forward, with a confirmation before anything changes.
- **Find your Amazon EKS clusters**: pick an AWS profile and Pesto lists the clusters in every region of that account, ready to connect.
- **See what ran**: the command history shows the last 30 commands, ready to copy.

## Install

Pesto is an early release for Macs with Apple Silicon.

1. Download the latest `.dmg` from the [Releases](../../releases) page.
2. Open it and drag **Pesto** into **Applications**.
3. If macOS says it can't verify the app, open **System Settings → Privacy & Security** and choose **Open Anyway**.

Prefer the terminal? This removes the download quarantine flag from the app, which has the same effect:

```
sudo xattr -rd com.apple.quarantine /Applications/Pesto.app
```

If `kubectl` or `helm` are missing, choose **Set up tools** in the top bar and Pesto downloads them for you. For Amazon EKS, Pesto signs in to AWS profiles (SSO, roles assumed from another profile with MFA, `credential_process` and access keys), lists clusters and imports them itself; neither the AWS CLI nor Granted is needed. Contexts imported with the AWS CLI before keep using it in kubectl until you switch them with **Use Pesto credentials** on the Cloud page.

## Amazon EKS and the AWS console

AWS profiles sign in from Pesto itself: SSO approval pages open in the browser you pick for SSO in Settings, and roles that need MFA ask for the code. Clusters you add from an AWS account get an **AWS** button that opens that cluster's page in the web console, in the browser you pick for the console. With Firefox, each profile can open in its own container, through the [Granted Containers](https://addons.mozilla.org/en-US/firefox/addon/granted/) or [Open external links in a container](https://addons.mozilla.org/en-US/firefox/addon/open-url-in-container/) add-on, so several accounts stay open side by side.

## Build it yourself

Install Rust, then run `cargo run` in this folder.

## More

- [Feature status](FEATURE-STATUS.md): what works today and what is still missing.
- [Technical notes](MECHANICS.md): how the app works under the hood.
- [Contributing](CONTRIBUTING.md), [code of conduct](CODE_OF_CONDUCT.md) and [security policy](SECURITY.md).

## License and trademarks

Pesto is released under the MIT license. Third-party components keep their own licences: the
Geist fonts (SIL Open Font License, `assets/fonts/OFL.txt`), libghostty-vt and its Rust bindings
(MIT, `vendor/`), and the Rust crates listed in `THIRD-PARTY-LICENSES.txt` inside the app bundle.

Pesto is an independent project. It is not affiliated with, endorsed by or sponsored by The Linux
Foundation, the Cloud Native Computing Foundation, Amazon Web Services, Apple, Mozilla, Ghostty,
Common Fate (Granted), Vercel or any other company or project named here. Kubernetes is a
registered trademark of The Linux Foundation. Amazon Web Services, AWS and Amazon EKS are
trademarks of Amazon.com, Inc. or its affiliates. macOS and Apple Silicon are trademarks of Apple
Inc. Firefox is a trademark of the Mozilla Foundation. Helm is a CNCF project. Other names are
trademarks of their respective owners and are used only to describe compatibility.
