export type ScoutSource = { url: string; host: string };

type Props = {
  text: string;
  sources?: ScoutSource[];
  onOpen: (url: string) => void;
};

export function ScoutNotice({ text, sources, onOpen }: Props) {
  return (
    <div className="scout-notice">
      <div className="scout-body">{text}</div>
      {!!sources?.length && (
        <div className="scout-sources">
          <span>来源</span>
          {sources.map((source) => (
            <a
              key={source.url}
              href={source.url}
              title={source.url}
              onClick={(event) => {
                event.preventDefault();
                onOpen(source.url);
              }}
            >
              {source.host}
            </a>
          ))}
        </div>
      )}
    </div>
  );
}
