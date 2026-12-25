import schemaTemplate from "../../../adapters/gptbots-flock/openapi.json?raw";

export const cloudDefaults = {
  generic: "muse",
  "gptbots-tool": "gptbots",
  "gptbots-bridge": "gptbots",
  "grok-bridge": "grok-api",
  "orca-bridge": "orca",
};

export type CloudKit = keyof typeof cloudDefaults;

export function bridgeCommand(kit: CloudKit, peer: string): string | null {
  switch (kit) {
    case "gptbots-bridge":
      return `flock cloud-bridge gptbots --peer ${peer} --region sg`;
    case "grok-bridge":
      return `flock cloud-bridge grok --peer ${peer} --model MODEL_ID`;
    case "orca-bridge":
      return `flock cloud-bridge orca --peer ${peer} --room ROOM_ID --session SESSION_ID`;
    default:
      return null;
  }
}

export const toolScopes = [
  "federation:info",
  "federation:peers",
  "federation:dispatch",
  "federation:rooms:read",
];
export const bridgeScopes = ["cloud:inbox", "cloud:reply"];

export function gptBotsSchema(baseUrl: string, node: string): string | null {
  let url: URL;
  try {
    url = new URL(baseUrl);
  } catch {
    return null;
  }
  if (url.protocol !== "https:" || url.username || url.password || url.search || url.hash) {
    return null;
  }
  const schema = JSON.parse(schemaTemplate);
  schema.servers[0].url = url.href.replace(/\/+$/, "");
  const body = schema.paths["/api/v1/federation/dispatch"].post.requestBody;
  const fields = body.content["application/json"].schema.properties;
  fields.origin_node_id.enum = [node];
  fields.origin_peer_id.enum = [node];
  return JSON.stringify(schema, null, 2);
}
