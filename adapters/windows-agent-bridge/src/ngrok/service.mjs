// Plans only. In particular never pass a private config to a child process.
export function servicePlan(info) {
  const {service, pids = [], msix, cli, listeners = []} = info;
  let decision;
  if (service) decision = service.state === 'Running' ? 'preserve_running_service' : 'review_existing_service';
  else if (pids.length) decision = 'preserve_existing_process';
  else if (listeners.length || info.reason === 'PORT_CONFLICT') decision = 'resolve_port_conflict';
  else if (msix) decision = 'review_msix';
  else if (!cli || !info.version || info.status === 'blocked') decision = 'review_binary';
  else decision = 'standalone_review';
  return {
    dryRun: true, decision,
    running: service?.state === 'Running' || pids.length > 0,
    guidance: {
      preserve_running_service: 'Leave the existing service running. Identify its owner and configuration privately. Do not install, restart or launch another agent.',
      review_existing_service: 'Check service ownership, existing routes and protected config privately. Do not reinstall or start an unknown service.',
      preserve_existing_process: 'An agent process exists. Identify its owner privately. Do not kill it or start a second copy.',
      resolve_port_conflict: 'Resolve the owner of 4040 before service planning. Do not stop unrelated programs.',
      review_msix: 'A WindowsApps alias may use a per-user store. Use the supported MSIX workflow or a separately approved stable standalone binary for a service.',
      review_binary: 'A usable standalone agent was not verified. Keep the endpoint offline.',
      standalone_review: 'Review a dedicated standalone agent and two private, access-controlled files with an administrator. The service runs all configured endpoints.',
    }[decision],
    ...(decision === 'standalone_review' ? {
      reviewOnly: [
        'ngrok.exe service install --config "<absolute-private-base.yml>,<absolute-reviewed-endpoint.yml>"',
        'ngrok.exe service start',
      ],
    } : {}),
  };
}
