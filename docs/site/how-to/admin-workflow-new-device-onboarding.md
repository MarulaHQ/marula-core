---
description: "Register a new client device or link an existing asset, then complete the evidence-gated onboarding checklist and follow-up tasks."
---

# How to use the new-device onboarding workflow

> **Audience:** admin — this guide is for workspace administrators and service desk staff who onboard client devices.

The **New-device onboarding** workflow is a seeded default template with the stable key `new-device-onboarding`. It acts on an `asset` subject, runs manually, and works with AI switched off. Side effects are marked external, so the seeded copy installs paused until you confirm setup and enable it.

## Start a run

Open the client record and use the **New-device onboarding** panel to start a run in one of two ways:

- **Create a new device.** Fill in the device name, asset tag, type, optional serial number and optional site. Starting the run creates the device asset through the normal asset validation path and binds the run to that asset.
- **Link an existing asset.** Pick one of the client's existing assets. The run binds to that asset and does not create a second row.

You can also open an asset record and use **Run now** in **Workflows & tasks**, or start the workflow from the studio. A run started for a new device requires an idempotency key so a retry returns the same asset instead of creating another one.

A duplicate asset tag or serial is refused with a typed conflict. The server does not create a second `device_assets` row; resolve the conflict on the existing record or choose the correct tag or serial and start again.

## Steps and evidence

Each required step is a `human.task` assigned to the person who started the run, with a relative due date and expiry. Completion requires the listed typed fields and an evidence note. A step may instead be waived with a reason, and the actor is recorded.

| Step | Due | What to record |
| --- | --- | --- |
| Confirm the asset record | 1 day | Confirm the asset exists on the right client and optional site with the correct type, tag and serial, or record a manual correction and reference the asset record. |
| Deploy the agreed monitoring or management agent | 2 days | Check whether an existing connector or agent reports the device and link its observed record, or record manual evidence such as the tool, site code, installer reference or attachment. Choose not_applicable only when no agent was agreed. |
| Label the device | 2 days | Use **Print label** on the asset page with the existing label template and print flow, or record the assigned label code. Record the print state honestly: browser print, desktop ZPL, label code recorded, not printed because no transport exists, or not applicable. |
| Record access and credential checks | 3 days | Record references to existing vault secret records, document records or password entries. Never paste passwords, API keys, private keys or other secret values into the task, its fields or the note. |

Each task expires after a deadline and fails the run on expiry, so an incomplete step cannot silently pass. A run completes only after every required step is completed or waived.

## Follow-up tasks

After the checklist, the run creates or reuses a project named `Device onboarding — {tag}` and three follow-up project tasks:

- Client sign-off for the new device
- Reconcile asset inventory for the new device
- Verify backup and monitoring for the new device

The tasks appear in normal project task views and Today/My work. When `assignee_id` is supplied they are assigned to that active staff user, and when `follow_up_due_date` is supplied that date becomes their due date.

## Start the workflow with the API

Start for a new device on a client with no asset subject. The run creates the asset through the normal asset path and returns its id as `subject_id`:

```bash
curl -X POST "$MARULA_API_URL/api/v1/workflows/documents/$WORKFLOW_ID/run" \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"subject_kind":"asset","idempotency_key":"device-acme-nb0142-2027-01","inputs":{"client_id":"<client-uuid>","device_name":"Reception laptop","device_type":"laptop","device_tag":"NB-0142","device_serial":"SN-0142","site_id":"<site-uuid>"}}'
```

To link an existing asset instead, pass its id as `subject_id` (or pass `existing_asset_id` together with `client_id` when starting without a subject):

```bash
curl -X POST "$MARULA_API_URL/api/v1/workflows/documents/$WORKFLOW_ID/run" \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"subject_kind":"asset","subject_id":"<asset-uuid>"}'
```

Other optional inputs are `monitoring_provider`, `monitoring_reference`, `assignee_id` and `follow_up_due_date`. Unknown inputs are refused.

## Permissions, client scope and visibility

Starting a run requires workflow admin edit permission. Creating a new asset additionally requires the clients create grant, and the caller must be able to see the client under its restricted visibility list. Linking an asset checks that the caller can open the asset's client.

Tasks and runs for a restricted client are hidden from staff outside that client's scope. The device record shows its latest **Onboarding status** with a link to the run timeline, and the client record lists recent onboarding runs for its assets. Run steps and task completions are recorded on the workflow timeline and audit trail.

## What it deliberately does not do

The workflow does not install or deploy a remote monitoring agent, discover devices on the network, print a label automatically, or copy credentials into workflow data. It references existing connector records and the existing label print flow; a person records the real outcome. When a printer, label template or desktop transport is unavailable, the step records that clear state instead of a false printed result. The template is deterministic: it contains no AI nodes.

## Related pages

- [Workflow templates and default workflows](admin-workflow-templates.md)
- [Complete workflow tasks and read runs](admin-workflow-tasks-runs.md)
- [How to use the new-client onboarding workflow](admin-workflow-new-client-onboarding.md)
- [Set up labels and label templates](admin-labels.md)
- [Workflow Studio canvas](admin-workflow-studio.md)
