import {servicePlan} from './service.mjs';
import {cloudBundle, writeBundle} from './bundle.mjs';
import {renderEndpoint, writeEndpoint, checkNativeConfig} from './config.mjs';
import {verifyHttps} from './health.mjs';
import {guard} from '../core/errors.mjs';
import {publicOrigin} from '../config/schema.mjs';

export function wizardSteps(origin, service) {
  const domain = origin ?? '<your assigned HTTPS origin>';
  return [
    {id: 'account', title: 'Sign up or sign in privately',
      action: 'Open https://dashboard.ngrok.com/signup or https://dashboard.ngrok.com/login yourself. Keep all account details in the browser.'},
    {id: 'domain', title: 'Confirm the free static dev domain',
      action: 'Open https://dashboard.ngrok.com/domains and claim or copy the assigned dev domain. Free accounts normally get one fixed name. Supply only its HTTPS origin via --url. Selected ' + domain + '.'},
    {id: 'storage', title: 'Store access privately outside the bridge',
      action: 'Pause here. In a separate private, non-recorded session use the official ngrok config add-authtoken workflow or a Windows user-protected store. Keep the dedicated private base file outside this workspace with restrictive ACLs. Never paste a value here.'},
    {id: 'endpoint', title: 'Review the endpoint and loopback checks',
      action: 'Use --write to create state/plans/ngrok-endpoint.yml after validation. Upstream is http://127.0.0.1:47200. Confirm health and a single loopback listener. Preserve the original public Host. Do not replace an existing ngrok config.'},
    {id: 'service', title: 'Review Windows service ownership',
      action: service.guidance + ' MSIX may redirect LocalAppData. Only for an approved new standalone setup, review ngrok service install with explicit config and ngrok service start. This wizard changes no services.'},
    {id: 'https', title: 'Check the local and public health responses',
      action: 'Run health and then verify-https --url ' + domain + ' after the tunnel is approved. A 403 can require declaring the exact external URL in Flock first. Keep any-host access disabled. Never rewrite Host to localhost.'},
    {id: 'bundle', title: 'Review the Flock URL and CloudPull plan',
      action: 'In local Flock federation settings keep loopback and set only the reviewed external HTTPS URL. Run cloud-bundle --url ' + domain + ' --write. Bind a new identity privately, grant only cloud:inbox and cloud:reply and opt in one approved test room. Never paste an access value into this wizard.'},
    {id: 'problems', title: 'If a check is blocked',
      action: 'See docs/ngrok-guide.md for MSIX paths, an existing ngrok.exe, ports 4040/47200, private login, firewall, traffic policy, service and host allowlist checks. No public test was implied by config validation.'},
  ];
}

// Interactive mode requests acknowledgments and the public HTTPS origin only.
// Account and storage steps never accept a private value.
export async function wizard({ngrok, flock, origin, write = false, confirm, selectOrigin, check = false}) {
  if (origin) publicOrigin(origin);
  guard(!(write || check) || origin || (confirm && selectOrigin), 'URL_INVALID');
  const info = await ngrok.healthCheck();
  const local = await flock.healthCheck();
  const service = servicePlan(info);
  const steps = wizardSteps(origin, service);
  const plan = {dryRun: !write, changesSystem: false, local, ngrok: info, service, steps, https: 'not_checked'};
  if (origin) {
    plan.endpoint = renderEndpoint(origin);
    plan.bundle = cloudBundle(origin);
  }
  for (let i = 0; i < steps.length; i++) {
    const step = steps[i];
    if (step.id === 'domain' && !origin && selectOrigin) {
      const chosen = await selectOrigin(step);
      if (chosen) {
        origin = publicOrigin(chosen);
        steps.splice(0, steps.length, ...wizardSteps(origin, service));
        plan.endpoint = renderEndpoint(origin);
        plan.bundle = cloudBundle(origin);
      }
    } else if (confirm && !(await confirm(step, {write, check, endpoint: plan.endpoint}))) {
      return {...plan, pausedAt: step.id};
    }
    if (step.id === 'domain' && !origin) return {...plan, pausedAt: 'domain'};
    if (step.id === 'endpoint' && origin) {
      if (info.cli) plan.validation = await checkNativeConfig(ngrok.meta.exe, origin);
      else plan.validation = {status: 'native_check_unavailable'};
      if (write) {
        guard(local.status === 'healthy' && local.loopbackOnly, 'HEALTH_UNVERIFIED');
        guard(plan.validation.status === 'valid', 'CONFIG_MISMATCH');
        plan.endpointFile = writeEndpoint(origin);
      }
    }
    if (step.id === 'https' && check) {
      plan.https = await verifyHttps(origin, flock);
      if (plan.https.status !== 'verified') return {...plan, pausedAt: 'https'};
    }
    if (step.id === 'bundle' && write && (!check || plan.https.status === 'verified')) {
      plan.bundleFile = writeBundle(origin);
    }
  }
  return {...plan, pausedAt: confirm ? (check ? 'manual_registration' : 'https') : 'account'};
}
