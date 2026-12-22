import { useState, useMemo } from 'react';
import { ArrowDown, ArrowUp, MoreVertical, Trash2, Edit, Power, PowerOff, Pencil, FileCode, FolderOpen } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Switch } from '@/components/ui/switch';
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from '@/components/ui/context-menu';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { ScrollArea } from '@/components/ui/scroll-area';
import { PanelEmptyState } from '@/components/layout/PanelEmptyState';
import { useRulesStore, RuleGroup } from '@/stores/rules';
import { useDiscardConfirm } from '@/hooks/useDiscardConfirm';
import { cn } from '@/lib/utils';

interface RuleGroupListProps {
  className?: string;
  filter?: string;
}

export function RuleGroupList({ className, filter }: RuleGroupListProps) {
  const {
    groups,
    selectedGroupId,
    isReordering,
    selectGroup,
    toggleGroup,
    moveGroup,
    deleteGroup,
    renameGroup,
  } = useRulesStore();
  const { confirmDiscard, discardDialog } = useDiscardConfirm(() => useRulesStore.getState().isDirty);
  
  // Filter groups
  const filteredGroups = useMemo(() => {
    if (!filter) return groups;
    const query = filter.toLowerCase();
    return groups.filter((group) =>
      group.name.toLowerCase().includes(query) || group.folder?.toLowerCase().includes(query)
    );
  }, [groups, filter]);

  // With a filter, the neighbour a group would swap with may be hidden
  const canReorder = !isReordering && filteredGroups.length === groups.length;
  const firstId = groups[0]?.id;
  const lastId = groups[groups.length - 1]?.id;

  const sections = useMemo(() => {
    return filteredGroups.reduce<Array<{ folder: string | null; groups: RuleGroup[] }>>((result, group) => {
      const folder = group.folder?.trim() || null;
      const last = result[result.length - 1];
      if (!last || last.folder !== folder) {
        result.push({ folder, groups: [group] });
      } else {
        last.groups.push(group);
      }
      return result;
    }, []);
  }, [filteredGroups]);
  
  // Dialog states
  const [deleteDialogOpen, setDeleteDialogOpen] = useState(false);
  const [renameDialogOpen, setRenameDialogOpen] = useState(false);
  const [targetGroup, setTargetGroup] = useState<RuleGroup | null>(null);
  const [newName, setNewName] = useState('');

  const [renameError, setRenameError] = useState<string | null>(null);

  const handleSelect = (group: RuleGroup) => {
    if (group.id === selectedGroupId) return;
    confirmDiscard(() => selectGroup(group.id));
  };

  const handleToggle = async (group: RuleGroup) => {
    try {
      await toggleGroup(group.id, !group.enabled);
    } catch (e) {
      useRulesStore.setState({ error: `Failed to toggle "${group.name}": ${e}` });
    }
  };

  const openDeleteDialog = (group: RuleGroup) => {
    setTargetGroup(group);
    setDeleteDialogOpen(true);
  };

  const handleDelete = async () => {
    if (targetGroup) {
      try {
        await deleteGroup(targetGroup.id);
      } catch (e) {
        useRulesStore.setState({ error: `Failed to delete "${targetGroup.name}": ${e}` });
      }
      setDeleteDialogOpen(false);
      setTargetGroup(null);
    }
  };

  const openRenameDialog = (group: RuleGroup) => {
    setTargetGroup(group);
    setNewName(group.name);
    setRenameError(null);
    setRenameDialogOpen(true);
  };

  const handleRename = async () => {
    if (targetGroup && newName.trim()) {
      try {
        await renameGroup(targetGroup.id, newName.trim());
      } catch (e) {
        setRenameError(String(e));
        return;
      }
      setRenameDialogOpen(false);
      setTargetGroup(null);
      setNewName('');
    }
  };

  if (filteredGroups.length === 0) {
    return (
      <PanelEmptyState
        icon={FileCode}
        title={filter ? 'No matching groups' : 'No rule groups'}
        compact
        className={cn('pointer-events-none absolute inset-0', className)}
      />
    );
  }

  const renderGroupItem = (group: RuleGroup) => (
    <div
      className={cn(
        'group flex cursor-pointer items-center gap-1.5 rounded-md px-2 py-1.5 transition-colors',
        selectedGroupId === group.id
          ? 'bg-accent text-accent-foreground'
          : 'hover:bg-muted/50'
      )}
      onClick={() => handleSelect(group)}
    >
      {/* Toggle switch */}
      <Switch
        checked={group.enabled}
        onClick={(e) => {
          e.stopPropagation();
          void handleToggle(group);
        }}
        className="scale-[0.7] shrink-0"
      />
      
      {/* Group info - use w-0 to force truncation */}
      <div className="flex-1 w-0">
        <span 
          className={cn(
            'text-xs font-medium block truncate',
            !group.enabled && 'text-muted-foreground'
          )}
          title={group.name}
        >
          {group.name}
        </span>
      </div>
      
      {/* Actions menu */}
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button
            variant="ghost"
            size="icon"
            className="h-5 w-5 shrink-0 opacity-0 group-hover:opacity-100 data-[state=open]:opacity-100"
            onClick={(e) => e.stopPropagation()}
          >
            <MoreVertical className="h-3 w-3" />
          </Button>
        </DropdownMenuTrigger>
        {/* Menu clicks bubble through React to the row, which would select the group */}
        <DropdownMenuContent align="end" onClick={(e) => e.stopPropagation()}>
          <DropdownMenuItem onClick={() => handleSelect(group)}>
            <Edit className="h-4 w-4 mr-2" />
            Edit
          </DropdownMenuItem>
          <DropdownMenuItem onClick={() => openRenameDialog(group)}>
            <Pencil className="h-4 w-4 mr-2" />
            Rename
          </DropdownMenuItem>
          <DropdownMenuItem onClick={() => void handleToggle(group)}>
            {group.enabled ? (
              <>
                <PowerOff className="h-4 w-4 mr-2" />
                Disable
              </>
            ) : (
              <>
                <Power className="h-4 w-4 mr-2" />
                Enable
              </>
            )}
          </DropdownMenuItem>
          <DropdownMenuItem
            disabled={!canReorder || group.id === firstId}
            onClick={() => void moveGroup(group.id, -1)}
          >
            <ArrowUp className="h-4 w-4 mr-2" />
            Move up
          </DropdownMenuItem>
          <DropdownMenuItem
            disabled={!canReorder || group.id === lastId}
            onClick={() => void moveGroup(group.id, 1)}
          >
            <ArrowDown className="h-4 w-4 mr-2" />
            Move down
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem
            className="text-destructive focus:text-destructive"
            onClick={() => openDeleteDialog(group)}
          >
            <Trash2 className="h-4 w-4 mr-2" />
            Delete
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );

  return (
    <>
      <ScrollArea className={className}>
        <div className="space-y-0.5 p-2">
          {sections.map((section, sectionIndex) => (
            <div key={`${section.folder ?? 'ungrouped'}-${sectionIndex}`} className="space-y-0.5">
              {section.folder && (
                <div className="flex items-center gap-1.5 px-2 pb-1 pt-2 text-[10px] font-semibold uppercase text-muted-foreground first:pt-1">
                  <FolderOpen className="h-3 w-3 shrink-0" />
                  <span className="truncate" title={section.folder}>{section.folder}</span>
                </div>
              )}
              <div className={cn('space-y-0.5', section.folder && 'pl-3')}>
                {section.groups.map((group) => (
                  <ContextMenu key={group.id}>
                    <ContextMenuTrigger asChild>
                      {renderGroupItem(group)}
                    </ContextMenuTrigger>
                    <ContextMenuContent>
                      <ContextMenuItem onClick={() => handleSelect(group)}>
                        <Edit className="h-4 w-4 mr-2" />
                        Edit
                      </ContextMenuItem>
                      <ContextMenuItem onClick={() => openRenameDialog(group)}>
                        <Pencil className="h-4 w-4 mr-2" />
                        Rename
                      </ContextMenuItem>
                      <ContextMenuItem onClick={() => void handleToggle(group)}>
                        {group.enabled ? (
                          <>
                            <PowerOff className="h-4 w-4 mr-2" />
                            Disable
                          </>
                        ) : (
                          <>
                            <Power className="h-4 w-4 mr-2" />
                            Enable
                          </>
                        )}
                      </ContextMenuItem>
                      <ContextMenuItem
                        disabled={!canReorder || group.id === firstId}
                        onClick={() => void moveGroup(group.id, -1)}
                      >
                        <ArrowUp className="h-4 w-4 mr-2" />
                        Move up
                      </ContextMenuItem>
                      <ContextMenuItem
                        disabled={!canReorder || group.id === lastId}
                        onClick={() => void moveGroup(group.id, 1)}
                      >
                        <ArrowDown className="h-4 w-4 mr-2" />
                        Move down
                      </ContextMenuItem>
                      <ContextMenuSeparator />
                      <ContextMenuItem
                        className="text-destructive focus:text-destructive"
                        onClick={() => openDeleteDialog(group)}
                      >
                        <Trash2 className="h-4 w-4 mr-2" />
                        Delete
                      </ContextMenuItem>
                    </ContextMenuContent>
                  </ContextMenu>
                ))}
              </div>
            </div>
          ))}
          <p className="px-2 pt-2 text-[10px] leading-4 text-muted-foreground">
            Rules apply from top to bottom. When two set the same thing, the first one wins.
          </p>
        </div>
      </ScrollArea>

      {discardDialog}

      {/* Delete Confirmation Dialog */}
      <AlertDialog open={deleteDialogOpen} onOpenChange={setDeleteDialogOpen}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete Rule Group</AlertDialogTitle>
            <AlertDialogDescription>
              Are you sure you want to delete "{targetGroup?.name}"? This action cannot be undone.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction
              onClick={handleDelete}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
            >
              Delete
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      {/* Rename Dialog */}
      <Dialog open={renameDialogOpen} onOpenChange={setRenameDialogOpen}>
        <DialogContent className="sm:max-w-[425px]">
          <DialogHeader>
            <DialogTitle>Rename Rule Group</DialogTitle>
            <DialogDescription>
              Enter a new name for this rule group.
            </DialogDescription>
          </DialogHeader>
          <div className="py-4">
            <Input
              value={newName}
              onChange={(e) => setNewName(e.target.value)}
              placeholder="Group name"
              onKeyDown={(e) => {
                if (e.key === 'Enter' && newName.trim()) {
                  handleRename();
                }
              }}
              autoFocus
            />
            {renameError && <p className="mt-2 text-xs text-destructive break-all">{renameError}</p>}
          </div>
          <DialogFooter>
            <Button variant="outline" onClick={() => setRenameDialogOpen(false)}>
              Cancel
            </Button>
            <Button onClick={handleRename} disabled={!newName.trim()}>
              Rename
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}
