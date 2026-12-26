// Fake of the core's model catalog: every model has three effort levels.
type Model = { id: string; name: string };
type Effort = "low" | "medium" | "high" | "xhigh";
type BaseModel = { id: string; name: string; efforts: Effort[] };

export function baseModels(models: Model[]): BaseModel[] {
  return models.map((m) => ({ id: m.id, name: m.name, efforts: ["low", "medium", "high"] }));
}

export function effortFor(model: BaseModel, level: string | undefined): Effort | undefined {
  return model.efforts.find((e) => e === level);
}
