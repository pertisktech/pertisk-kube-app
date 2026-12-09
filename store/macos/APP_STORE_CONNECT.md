# Pertisk Kube — Mac App Store Connect

Paste these fields into App Store Connect. Confirm the URLs and the legal copyright name before you submit.

Bundle ID: `com.pertisk.ptkublet`  
SKU: `pertisk-kube-mac`  
Primary language: English (U.S.)  
Primary category: Developer Tools  
Secondary category: Utilities  
Version: `1.0.0` (first public release; the repo currently builds as `0.1.0`)  
Copyright: `© 2026 Pertisk`  
Age rating: 4+

## Name (12 / 30)

```
Pertisk Kube
```

## Subtitle (25 / 30)

```
Real-time cluster manager
```

## Promotional text (137 / 170)

Can be updated without shipping a new binary.

```
Watch pods, nodes, and workloads update live. Scale, restart, read logs, and edit YAML from a native Mac app that uses your own kubeconfig.
```

## Description

```
Pertisk Kube is a native Mac app for monitoring and managing the Kubernetes clusters you already run.

Connect with your kubeconfig. Workloads, nodes, networking, storage, and access control update as the cluster changes.

DASHBOARD
See cluster health, CPU and memory pressure, pod status, and node readiness at a glance.

WORKLOADS
Browse Deployments, StatefulSets, DaemonSets, Jobs, CronJobs, ReplicaSets, and Pods. Scale replicas, restart a rollout, read logs, open a shell, and port-forward from the app.

CLUSTER
Inspect nodes and cordon, uncordon, or drain them. Review namespaces and cluster events.

NETWORK AND STORAGE
Manage Services, Ingresses, Network Policies, Persistent Volumes, Persistent Volume Claims, and Storage Classes.

ACCESS AND CONFIGURATION
Edit ConfigMaps, Secrets, quotas, and RBAC with a YAML editor. Review autoscaling and pod disruption budgets.

ON YOUR MAC
Pertisk Kube talks to your Kubernetes API with your own credentials. There is no Pertisk account. Cluster data stays between this Mac and your API server.

You need a cluster this Mac can reach and a valid kubeconfig.
```

## Keywords (97 / 100)

No spaces. Do not repeat the app name. Apple rejects trademark stuffing, so competitor product names are left out.

```
kubernetes,k8s,cluster,devops,pods,yaml,kubectl,dashboard,containers,logs,ingress,rbac,helm,nodes
```

## What’s New

```
First release of Pertisk Kube for Mac. Monitor cluster health, manage workloads, and edit Kubernetes resources in real time.
```

## URLs

Replace these if the live pages differ.

| Field | Value |
| --- | --- |
| Support URL | https://pertisk.tech |
| Marketing URL | https://pertisk.tech |
| Privacy Policy URL | https://pertisk.tech/privacy |

Support URL and Privacy Policy URL are required. Both must load without a login.

## App Privacy (nutrition label)

Answer **Data Not Collected**.

The app has no account system and no analytics SDK. It reads the kubeconfig on this Mac and talks only to the Kubernetes API servers in that config. Credentials and cluster data are not sent to Pertisk.

If a later build adds crash reporting, updates, or a backup destination you operate, revisit this label before that version goes live.

## App Review notes

```
Pertisk Kube is a Kubernetes desktop client. It does not ship with a demo cluster.

To review it, install a local cluster (minikube, kind, or Docker Desktop Kubernetes) and place a kubeconfig at ~/.kube/config, or open the app and select a kubeconfig. The first screen is the cluster dashboard once a context connects.

The app requests Local Network access so it can reach API servers on a LAN (10.x / 192.168.x). It does not browse Bonjour services for discovery; that prompt is only for cluster endpoints.

com.apple.security.network.server is required. Pertisk Kube is not a public web or file server. The sandboxed app launches a bundled sidecar that accepts connections from this Mac: an HTTP and WebSocket API for the dashboard, live logs, and the host shell, plus local port-forwards that publish a Kubernetes Service on a local port. Outbound calls to the user's Kubernetes API use com.apple.security.network.client. The listener exists only so the app UI on this Mac can reach that sidecar.

No demo login is required.
```

Attach a screen recording of the dashboard, a workload list, and the YAML editor if the reviewer may not have a cluster.

## Export compliance

The app uses standard HTTPS to reach Kubernetes API servers and does not implement its own encryption. In App Store Connect, answer that the app uses encryption and qualifies for the standard exemption (HTTPS only).

## Screenshots

Drag these 2880×1800 PNGs into the Mac screenshot slot, in this order. They were captured from the live UI against `lab-ha-13900hx`.

1. `screenshots/01-dashboard.png`
2. `screenshots/06-workloads.png`
3. `screenshots/03-deployments.png`
4. `screenshots/04-deployment-detail.png`
5. `screenshots/05-pods.png`
6. `screenshots/02-nodes.png`
7. `screenshots/07-services.png`
8. `screenshots/08-resource-map.png`

Review them before upload. They include this lab’s node names, registry paths, a load-balancer address, and Secret names on the resource map (no secret values). Replace any frame you do not want on the public product page.

## Icon

Upload `AppIcon-1024.png` in this folder.

- 1024×1024 PNG
- sRGB, 72 dpi
- Opaque RGB, no alpha channel
- Square corners (macOS applies the rounded mask)
- No gloss and no drop shadow

`AppIcon-1024-preview.png` is only a visual check of the mask. Do not upload the preview.

Leave the in-app Tauri icons in `frontend/src-tauri/icons/` as they are. Those files are pre-rounded for the DMG build. The App Store file is a separate full-bleed asset.

## Build and upload

Version **1.0.0**, build **1**. This repo is a Tauri app, so Xcode is not used to compile it. `store/macos/publish-app-store.sh` produces the signed Mac App Store package. Upload that package with the Transporter app, or with `UPLOAD=1`.

Create the App Store Connect record and version 1.0.0 first. Then:

```bash
export MAS_PROVISIONING_PROFILE="$HOME/Downloads/Pertisk_Kube.provisionprofile"
store/macos/publish-app-store.sh check
store/macos/publish-app-store.sh
```

The package is written to `store/macos/dist/Pertisk-Kube-1.0.0-1.pkg`. In Transporter, add that pkg. To upload from the terminal, put the API key at `~/.private_keys/AuthKey_<KEY_ID>.p8` and run:

```bash
export APP_STORE_CONNECT_API_KEY_ID=XXXXXXXXXX
export APP_STORE_CONNECT_API_ISSUER_ID=xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx
UPLOAD=1 store/macos/publish-app-store.sh
```

You need an Apple Distribution (or 3rd Party Mac Developer Application) certificate and a 3rd Party Mac Developer Installer certificate. The script turns on the App Sandbox and Hardened Runtime, and signs the bundled backend.
