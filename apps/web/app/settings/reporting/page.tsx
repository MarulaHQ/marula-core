// /settings/reporting — BI export connectors and the curated analytics
// dataset feed (issue 424). The admin UI lives in a client component; this route
// stays a server component wrapper.
import { BiConnectionsSettings } from "../../../components/settings/bi-connections";

export default function ReportingSettingsPage(): React.JSX.Element {
  return <BiConnectionsSettings />;
}
