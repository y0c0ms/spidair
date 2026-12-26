// Fake of the core's model id translation: an effort level becomes a `@level` suffix.
type BaseModel = { id: string; name: string; efforts: string[] };

export function modelFor(id: string, level: string | undefined, catalog: BaseModel[]): string {
  const model = catalog.find((m) => m.id === id);
  return model && level && model.efforts.includes(level) ? `${id}@${level}` : id;
}
