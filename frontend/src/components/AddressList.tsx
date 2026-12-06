export function addressFamily(ip: string): 'IPv4' | 'IPv6' | '' {
  if (ip.includes(':')) return 'IPv6';
  if (ip.includes('.')) return 'IPv4';
  return '';
}

export function collectAddresses(...sources: Array<string | string[] | null | undefined>): string[] {
  const seen = new Set<string>();
  const addresses: string[] = [];
  const push = (value: string) => {
    const ip = value.trim();
    if (!ip || ip === '-' || seen.has(ip)) return;
    seen.add(ip);
    addresses.push(ip);
  };

  for (const source of sources) {
    if (!source) continue;
    if (Array.isArray(source)) {
      source.forEach((item) => push(String(item)));
    } else {
      source.split(',').forEach(push);
    }
  }

  return addresses;
}

export const AddressList = ({
  addresses,
  labeled = false,
  ipv4Only = false,
}: {
  addresses?: string[] | string | null;
  labeled?: boolean;
  ipv4Only?: boolean;
}) => {
  const collected = collectAddresses(addresses);
  const ipv4 = collected.filter((ip) => addressFamily(ip) === 'IPv4');
  const items = ipv4Only
    ? (ipv4.length ? ipv4 : collected.filter((ip) => addressFamily(ip) !== 'IPv6'))
    : collected;
  if (!items.length) return <span className="text-text-secondary">-</span>;

  if (!labeled) {
    return (
      <div className="flex flex-col gap-0.5 py-0.5">
        {items.map((ip) => (
          <span key={ip} className="font-mono text-xs leading-4 whitespace-nowrap text-text" title={addressFamily(ip) || ip}>
            {ip}
          </span>
        ))}
      </div>
    );
  }

  return (
    <div className="flex flex-col gap-1">
      {items.map((ip) => {
        const family = addressFamily(ip);
        return (
          <span
            key={ip}
            className="inline-flex items-center gap-2 px-2 py-0.5 rounded text-xs border border-border w-fit"
            style={{ backgroundColor: 'var(--color-hover)', color: 'var(--color-text)' }}
          >
            {family ? (
              <span className="text-[10px] font-medium uppercase tracking-wide text-text-secondary w-8">{family}</span>
            ) : null}
            <span className="font-mono">{ip}</span>
          </span>
        );
      })}
    </div>
  );
};
